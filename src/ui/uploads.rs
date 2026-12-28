//! Attachments belong to the draft that requested them. Only the inline
//! references survive in the ordinary draft history and undo stack.
use super::*;
use gpui::component::input::{InlineToken, InputContent};
use std::path::PathBuf;

pub(super) const HINT: &str = "Attach files or images for this conversation and its agents. Drop files here or paste an image. Delete a reference to remove it before sending.";

/// Text remains the durable payload. Every valid reference renders as an
/// atomic, labelled token and can be removed with one Backspace.
pub(super) fn content(text: impl Into<SharedString>) -> InputContent {
    let text = text.into();
    let mut content = InputContent::new(text.clone());
    for (range, name) in crate::uploads::labels(&text) {
        let path = SharedString::from(text[range.clone()].to_owned());
        let token = InlineToken::new(path.clone(), path).with_label(name.to_owned());
        let Ok(next) = content.with_token(range, token) else {
            // A malformed grapheme boundary must never lose draft text.
            return InputContent::new(text.clone());
        };
        content = next;
    }
    content
}

/// Rebuild presentation after user edits and undo without resetting the
/// text history or selection. During IME composition retry on the next edit.
pub(super) fn refresh(field: &Entity<TextareaState>, cx: &mut Context<Desk>) {
    let input = field.read(cx);
    let text = input.value();
    if crate::uploads::referenced(&text) || !input.tokens().is_empty() {
        let tokens = content(text);
        field.update(cx, |field, cx| {
            let _ = field.set_tokens(tokens, cx);
        });
    }
}

pub(super) use crate::uploads::{display, title_preview};

pub(super) struct Transfer {
    id: uuid::Uuid,
    field: Entity<TextareaState>,
    error: Option<String>,
}

enum Source {
    Files(Vec<PathBuf>),
    Clipboard(ClipboardItem),
}

impl Source {
    fn stage(
        self,
        project: &str,
        slug: &str,
        #[cfg(test)] fixture: Option<PathBuf>,
    ) -> anyhow::Result<String> {
        #[cfg(test)]
        if let Some(folder) = fixture {
            let scope = crate::uploads::Scope::in_root(&folder, project, slug, "test")?;
            return self.stage_with(|paths| scope.stage(paths), |bytes| scope.paste(bytes));
        }
        self.stage_with(
            |paths| crate::uploads::stage(project, slug, paths),
            |bytes| crate::uploads::paste(project, slug, bytes),
        )
    }

    fn stage_with(
        self,
        files: impl Fn(&[PathBuf]) -> anyhow::Result<String>,
        paste: impl Fn(&[u8]) -> anyhow::Result<String>,
    ) -> anyhow::Result<String> {
        match self {
            Self::Files(paths) => files(&paths),
            Self::Clipboard(item) => {
                let mut references = Vec::new();
                for entry in item.into_entries() {
                    match entry {
                        ClipboardEntry::Image(img) => references.push(paste(&img.bytes)?),
                        ClipboardEntry::ExternalPaths(paths) => {
                            references.push(files(paths.paths())?)
                        }
                        ClipboardEntry::String(_) => {}
                    }
                }
                Ok(references.join(" "))
            }
        }
    }
}

impl Desk {
    // Keep staged fixture images alive for previews and release them with the desk.
    #[cfg(test)]
    pub(super) fn fixture_uploads(&self) -> Option<PathBuf> {
        (self.project.id() == Project::root_id(std::path::Path::new("/fixture/studio"))).then(
            || {
                self.fixture_uploads
                    .get_or_init(|| tempfile::tempdir().unwrap())
                    .path()
                    .to_owned()
            },
        )
    }

    fn upload_field(&self) -> Option<&Entity<TextareaState>> {
        if !self.front
            || !self.loaded
            || self.view_only()
            || self.project.profile.is_none()
            || self.submitting.contains(&self.index)
            || self.agents.confirm.is_some()
        {
            return None;
        }
        if self.goal_editor.is_some() {
            return self.goal_attachment_field();
        }
        Some(if self.has_task() && !self.agents.edit_brief {
            &self.agents.reply
        } else {
            &self.brief
        })
    }

    pub(super) fn uploading(&self) -> bool {
        self.upload
            .as_ref()
            .is_some_and(|job| job.error.is_none() && self.upload_field() == Some(&job.field))
    }

    pub(super) fn upload_paste(
        cx: &Context<Self>,
    ) -> impl Fn(&ClipboardItem, &mut Window, &mut App) -> bool + use<> {
        let view = cx.weak_entity();
        move |item, window, cx| {
            if !item.entries().iter().any(|entry| {
                matches!(
                    entry,
                    ClipboardEntry::Image(_) | ClipboardEntry::ExternalPaths(_)
                )
            }) {
                return false;
            }
            let _ = view.update(cx, |this, cx| {
                this.attach(Some(Source::Clipboard(item.clone())), window, cx)
            });
            true
        }
    }

    pub(super) fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.attach(None, window, cx);
    }

    pub(super) fn drop_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attach(Some(Source::Files(paths.paths().to_vec())), window, cx);
    }

    fn attach(&mut self, source: Option<Source>, window: &mut Window, cx: &mut Context<Self>) {
        if self.uploading() {
            return;
        }
        let Some(field) = self.upload_field().cloned() else {
            return;
        };
        let index = self.index;
        let slug = self.project.items[index].slug.clone();
        let project = self.project.id();
        #[cfg(test)]
        let fixture = self.fixture_uploads();
        let actor = self.agents.thread.agent.clone();
        let id = uuid::Uuid::new_v4();
        self.upload = Some(Transfer {
            id,
            field: field.clone(),
            error: None,
        });
        cx.notify();
        let picker = source.is_none().then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some("Attach files and images".into()),
            })
        });
        cx.spawn_in(window, async move |view, cx| {
            let source = if let Some(picker) = picker {
                match picker.await {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => Ok(Some(Source::Files(paths))),
                    Ok(Ok(_)) => Ok(None),
                    _ => Err(
                        "Could not open the file picker. Drop files into the message instead."
                            .to_string(),
                    ),
                }
            } else {
                Ok(source)
            };
            let result = match source {
                Ok(Some(source)) => {
                    cx.background_spawn(async move {
                        source
                            .stage(
                                &project,
                                &slug,
                                #[cfg(test)]
                                fixture,
                            )
                            .map(Some)
                            .map_err(|e| format!("{e:#}"))
                    })
                    .await
                }
                Ok(None) => Ok(None),
                Err(message) => Err(message),
            };
            let _ = view.update_in(cx, |this, window, cx| {
                if this.upload.as_ref().is_none_or(|job| job.id != id) {
                    return;
                }
                this.upload = None;
                cx.notify();
                if this.index != index
                    || this.upload_field() != Some(&field)
                    || this.agents.thread.agent != actor
                {
                    return;
                }
                match result {
                    Ok(Some(reference)) => {
                        field.update(cx, |input, cx| {
                            // Append so an active selection or leading /goal is never replaced.
                            let text = input.value();
                            let at = text.len();
                            let space = if text.is_empty() || text.ends_with(char::is_whitespace) {
                                ""
                            } else {
                                " "
                            };
                            input.set_selected_range(at..at, cx);
                            input.insert(format!("{space}{reference} "), window, cx);
                            input.focus(window, cx);
                        });
                    }
                    Ok(None) => {}
                    Err(message) => {
                        this.upload = Some(Transfer {
                            id,
                            field,
                            error: Some(message),
                        })
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn attachment_note(&self, draft: &str, cx: &Context<Self>) -> Option<AnyElement> {
        let job = self
            .upload
            .as_ref()
            .filter(|job| self.upload_field() == Some(&job.field));
        let count = crate::uploads::count(draft);
        let (label, color) = match job {
            Some(Transfer {
                error: Some(message),
                ..
            }) => (message.clone(), WARN),
            Some(_) => ("Preparing attachments…".into(), MUTED),
            None if count != 0 => (
                format!(
                    "{} · available to this conversation’s agents on send",
                    agent::count_label(count, "attachment")
                ),
                MUTED,
            ),
            _ => return None,
        };
        let detail = label.clone();
        Some(
            row()
                .id("attachment-status")
                .test_support()
                .role(Role::Status)
                .aria_label(label.clone())
                .gap_2()
                .min_w_0()
                .h(px(22.))
                .child(icon(IconName::Paperclip, 14., color))
                .child(text(label, META, color).min_w_0().flex_1().truncate())
                .when(job.is_some(), |bar| {
                    bar.child(
                        tool(
                            "cancel-attachment",
                            IconName::X,
                            "Dismiss attachment request",
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.upload = None;
                            cx.notify();
                        })),
                    )
                })
                .tooltip(move |window, cx| {
                    Tooltip::new(format!("{detail}\n{HINT}"))
                        .max_w(px(310.))
                        .build(window, cx)
                })
                .into_any_element(),
        )
    }
}
