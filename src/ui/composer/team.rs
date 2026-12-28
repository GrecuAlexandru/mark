//! Team permissions live in the editable message. A menu choice edits the
//! prefix once, leaving the assignment and the normal Send action alone.
use super::*;
use crate::harness::delegation::instruction;
use gpui::component::menu::{PopupMenu, PopupMenuItem};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Team,
    Goal,
    Views,
}

impl Command {
    /// Insert only the missing words. Preserve the owner's whitespace, role
    /// mentions, quoted commands and multi-line assignment byte for byte.
    fn insertion(self, draft: &str) -> Option<(usize, String)> {
        let parsed = instruction(draft);
        let prefix = draft[..draft.len() - parsed.text.len()].trim_end();
        let has = |word| prefix.split_whitespace().any(|w| w == word);
        let team = has("/team");
        let (at, words) = match self {
            Self::Goal if !parsed.goal => (0, if team { "/goal" } else { "/goal /team" }),
            Self::Team | Self::Goal if !team => (prefix.len(), "/team"),
            Self::Views if !parsed.grant.views() => {
                let words = if team || has("@opus") {
                    "/views"
                } else {
                    "/team /views"
                };
                (prefix.len(), words)
            }
            _ => return None,
        };
        let left = if at == 0 { "" } else { " " };
        let right = if at == 0 || at == draft.len() {
            " "
        } else {
            ""
        };
        Some((at, format!("{left}{words}{right}")))
    }
}

impl Desk {
    fn team_field(&self) -> Option<&Entity<TextareaState>> {
        if !self.loaded
            || !self.is_chat()
            || self.submitting.contains(&self.index)
            || self.agents.provider(self.index) != Provider::Codex
            || self.agents.confirm.is_some()
            || self.viewing_child()
        {
            return None;
        }
        if !self.has_task() {
            return Some(&self.brief);
        }
        let panel = self.agents.panels.get(&self.index)?;
        matches!(
            self.followup_target(panel),
            Some(Followup::Resume | Followup::Start(Provider::Codex))
        )
        .then_some(&self.agents.reply)
    }

    fn team_views_available(&self) -> bool {
        self.project.profile_source().is_some()
            && self
                .project
                .profile
                .as_ref()
                .is_some_and(|p| !p.inventory.as_os_str().is_empty())
    }

    pub(super) fn team_actions(
        &self,
        menu: PopupMenu,
        desk: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        let Some(field) = self.team_field() else {
            return menu;
        };
        let draft = field.read(cx).value();
        let index = self.index;
        let fresh = !self.has_task();
        let views = self.team_views_available();
        let mut menu = menu.min_w(px(306.)).separator();
        for (command, glyph, label, syntax, hint) in [
            (
                Command::Team,
                IconName::Bot,
                "Astra tests and Opus review",
                "/team",
                if fresh {
                    "Ask Astra Medium to test and Opus 5.6 High to review the design. Both can run commands and edit this checkout."
                } else {
                    "Astra and Opus can run commands and edit this checkout. For chats created before team tools, start a new chat with Ctrl+N."
                },
            ),
            (
                Command::Goal,
                IconName::ListChecks,
                if instruction(&draft).goal {
                    "Add team to goal"
                } else {
                    "Continuous team goal"
                },
                "/goal /team",
                "Astra and Opus can edit this checkout until the goal is complete, blocked or paused. Use /goal=250k for an optional token limit.",
            ),
            (
                Command::Views,
                IconName::Image,
                if views {
                    "Compare designs with Opus"
                } else {
                    "Views need a trusted profile"
                },
                "/views",
                "Share desktop and mobile screenshots with Opus to propose a second design. Compare both in Chromium and choose which one to keep.",
            ),
        ] {
            let desk = desk.clone();
            let disabled =
                command == Command::Views && !views || command.insertion(&draft).is_none();
            menu = menu.item(
                PopupMenuItem::element(move |_, _| {
                    row()
                        .id(syntax)
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .justify_between()
                        .child(div().min_w_0().truncate().child(label))
                        .child(caption(syntax).font_family(MONO).flex_shrink_0())
                        .tooltip(move |window, cx| {
                            Tooltip::new(hint).max_w(px(280.)).build(window, cx)
                        })
                })
                .icon(glyph)
                .accessibility_label(format!("{label}  {syntax}"))
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    let _ = desk.update(cx, |this, cx| {
                        if this.index != index
                            || fresh == this.has_task()
                            || command == Command::Views && !this.team_views_available()
                        {
                            return;
                        }
                        let Some(field) = this.team_field() else {
                            return;
                        };
                        field.update(cx, |field, cx| {
                            let Some((at, words)) = command.insertion(&field.value()) else {
                                return;
                            };
                            // A single native edit preserves undo and emits the same
                            // change event as typing, including draft persistence.
                            field.set_selected_range(at..at, cx);
                            field.insert(words, window, cx);
                            let end = field.value().len();
                            field.set_selected_range(end..end, cx);
                            field.focus(window, cx);
                        });
                        cx.notify();
                    });
                }),
            );
        }
        menu
    }
}
