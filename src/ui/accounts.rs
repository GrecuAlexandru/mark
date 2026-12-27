//! Connecting a subscription. The official client signs in by itself. This
//! shows what it is waiting for, and never sees a credential.
use super::*;
use crate::harness::{
    installed,
    login::{Reply, Step, opens_browser},
};
use uuid::Uuid;

/// Whether an account can be used, as far as its client has said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Unknown,
    Ready,
    Missing,
    SignedOut(String),
    Trouble(String),
}
impl Access {
    /// Nothing works until its owner installs or signs in.
    pub fn closed(&self) -> bool {
        matches!(self, Self::Missing | Self::SignedOut(_))
    }
}

/// The subscription that pays, as opposed to the agent that runs.
pub(super) fn account_name(p: Provider) -> &'static str {
    match p {
        Provider::Codex => "ChatGPT",
        Provider::Claude => "Claude",
        Provider::OpenCode => "OpenCode",
    }
}
fn plan(p: Provider) -> &'static str {
    match p {
        Provider::Codex => "Sign in with your ChatGPT plan",
        Provider::Claude => "Sign in with your Claude plan",
        Provider::OpenCode => "Sign in with your OpenCode Go plan",
    }
}
/// The vendor's own installer and its guide.
fn installer(p: Provider) -> (&'static str, &'static str) {
    match p {
        Provider::Codex => (
            "npm install -g @openai/codex",
            "https://developers.openai.com/codex/cli",
        ),
        Provider::Claude => (
            "curl -fsSL https://claude.ai/install.sh | bash",
            "https://code.claude.com/docs/en/setup",
        ),
        Provider::OpenCode => (
            "curl -fsSL https://opencode.ai/v2/install | bash",
            "https://opencode.ai/docs/cli",
        ),
    }
}

enum Stage {
    /// Its client has to be installed first.
    Install,
    Starting,
    Waiting {
        url: String,
        code: Option<String>,
    },
    Failed(String),
}

/// One sign-in per account, whichever project it was started from.
#[derive(Default)]
pub(super) struct Logins([Option<Login>; Provider::ALL.len()]);
struct Login {
    id: Uuid,
    stage: Stage,
    owner: Handle,
}
impl Global for Logins {}
impl Logins {
    fn stage(&self, p: Provider) -> Option<&Stage> {
        self.0[p.slot()].as_ref().map(|l| &l.stage)
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn fixture_id(&self, p: Provider) -> Uuid {
        self.0[p.slot()].as_ref().unwrap().id
    }
}

/// Whether the client is waiting for its owner in the browser.
pub(super) fn signing_in(p: Provider, cx: &App) -> bool {
    matches!(
        cx.try_global::<Logins>().and_then(|l| l.stage(p)),
        Some(Stage::Starting | Stage::Waiting { .. })
    )
}

impl Desk {
    /// Start the sign-in, and keep its progress in view.
    pub(super) fn connect(&mut self, p: Provider, window: &mut Window, cx: &mut Context<Self>) {
        if signing_in(p, cx) {
            return;
        }
        let id = Uuid::new_v4();
        if p == Provider::Claude {
            self.login_code
                .update(cx, |field, cx| field.set_value("", window, cx));
        }
        let stage = if models::access(p, cx) == Access::Missing && !installed(p) {
            Stage::Install
        } else if self.tx.send(Request::Connect(p, id)).is_ok() {
            models::starting_login(p, cx);
            Stage::Starting
        } else {
            Stage::Failed("The workspace has stopped. Restart Mark.".into())
        };
        cx.default_global::<Logins>().0[p.slot()] = Some(Login {
            id,
            stage,
            owner: self.tx.clone(),
        });
        if !self.connecting_here(cx) {
            self.dismiss(window, cx);
            self.usage_open = true;
        }
        cx.notify();
    }

    fn cancel_connect(&mut self, p: Provider, cx: &mut Context<Self>) {
        if let Some(login) = cx.default_global::<Logins>().0[p.slot()].take() {
            let _ = login
                .owner
                .send(Request::ConnectReply(p, login.id, Reply::Cancel));
            self.copied_code = None;
            if !matches!(login.stage, Stage::Install) {
                self.fetch_model_list(p, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn connect_step(
        &mut self,
        p: Provider,
        id: Uuid,
        step: Step,
        cx: &mut Context<Self>,
    ) {
        let login = &mut cx.default_global::<Logins>().0[p.slot()];
        // A late step from a previous login must never open its page or
        // consume the code intended for the replacement.
        let Some(current) = login.as_mut().filter(|l| l.id == id) else {
            return;
        };
        match step {
            Step::Page { url, code } => {
                current.stage = Stage::Waiting {
                    url: url.clone(),
                    code,
                };
                if !opens_browser(p) {
                    cx.open_url(&url);
                }
            }
            Step::Failed(error) => current.stage = Stage::Failed(error),
            Step::Done => {
                *login = None;
                self.copied_code = None;
                self.fetch_model_list(p, cx);
            }
        }
        cx.notify();
    }

    /// Notice a client that was just installed, without being asked.
    pub(super) fn watch_install(&mut self, cx: &mut Context<Self>) {
        for p in Provider::ALL {
            let waiting = cx
                .try_global::<Logins>()
                .is_some_and(|l| matches!(l.stage(p), Some(Stage::Install)));
            if waiting && installed(p) {
                cx.global_mut::<Logins>().0[p.slot()] = None;
                self.fetch_model_list(p, cx);
            }
        }
    }

    fn send_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.login_code.read(cx).value().trim().to_owned();
        if code.is_empty() {
            return;
        }
        if let Some(login) = &cx.default_global::<Logins>().0[Provider::Claude.slot()]
            && matches!(login.stage, Stage::Waiting { .. })
        {
            let _ = login.owner.send(Request::ConnectReply(
                Provider::Claude,
                login.id,
                Reply::Code(code),
            ));
        }
        self.login_code
            .update(cx, |field, cx| field.set_value("", window, cx));
    }
    pub(super) fn code_field(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let field = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Paste a code, if the page shows one")
        });
        cx.subscribe_in(&field, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.send_code(window, cx);
            }
        })
        .detach();
        field
    }

    /// Nothing can be sent yet, so a new conversation starts here.
    pub(super) fn unconnected(&self, cx: &App) -> bool {
        self.project.profile.is_some()
            && Provider::ALL
                .into_iter()
                .all(|p| models::access(p, cx).closed())
    }
    fn connecting_here(&self, cx: &App) -> bool {
        self.is_chat() && !self.has_task() && self.finder.is_none() && self.unconnected(cx)
    }

    pub(super) fn welcome_accounts(&self, cx: &Context<Self>) -> Option<Div> {
        self.connecting_here(cx).then(|| {
            column()
                .pb_2()
                .child(heading("Connect a subscription").pb_1())
                .child(
                    text(
                        "Mark works through the official clients. They keep your sign-in, and Mark never sees it.",
                        UI,
                        MUTED,
                    )
                    .line_height(px(20.))
                    .pb_3(),
                )
                .children(Provider::ALL.into_iter().map(|p| {
                    column()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .py_2()
                        .child(self.connection(p, "welcome", cx))
                }))
        })
    }

    /// The name of an account beside the one thing to do about it.
    pub(super) fn account_head(&self, p: Provider, button: Button) -> Div {
        row()
            .h(px(ROW))
            .child(
                text(account_name(p), UI, INK)
                    .font_weight(FontWeight::MEDIUM)
                    .flex_1(),
            )
            .child(button)
    }

    /// An account that is not connected, or is being connected.
    pub(super) fn connection(&self, p: Provider, place: &'static str, cx: &Context<Self>) -> Div {
        let access = models::access(p, cx);
        let id = |name: &str| SharedString::from(format!("{name}-{place}-{p:?}"));
        let cancel = || {
            action(id("cancel"), "Cancel")
                .ghost()
                .text_color(rgb(MUTED))
                .on_click(cx.listener(move |this, _, _, cx| this.cancel_connect(p, cx)))
        };
        let connect = |label: &'static str| {
            action(id("connect"), label)
                .on_click(cx.listener(move |this, _, window, cx| this.connect(p, window, cx)))
        };
        let head = |button: Button| column().child(self.account_head(p, button));
        let words = |s: String, color| text(s, META, color).line_height(px(18.));
        let link = |name: &str, label: &'static str, url: String| {
            action(id(name), label)
                .ghost()
                .text_color(rgb(BODY))
                .ml(px(-9.))
                .on_click(move |_, _, cx| cx.open_url(&url))
        };
        let copy = |value: String, hint: &'static str| {
            let shown = self.copied_code.as_ref() == Some(&value);
            tool(
                id("copy"),
                if shown {
                    IconName::Check
                } else {
                    IconName::Copy
                },
                hint,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                this.copied_code = Some(value.clone());
                cx.notify();
            }))
        };
        let code_box = |value: String, size: f32, hint: &'static str| {
            row()
                .my_1()
                .h(px(34.))
                .pl_3()
                .pr_1()
                .rounded(px(8.))
                .bg(rgb(WELL))
                .border_1()
                .border_color(rgb(LINE))
                .child(
                    text(value.clone(), size, INK)
                        .font_family(MONO)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(copy(value, hint))
        };
        match cx.try_global::<Logins>().and_then(|l| l.stage(p)) {
            Some(Stage::Install) => {
                let (command, guide) = installer(p);
                head(cancel())
                    .child(words(
                        format!(
                            "Install the {} client first. Run this in a terminal.",
                            agent::provider_name(p)
                        ),
                        MUTED,
                    ))
                    .child(code_box(command.into(), META, "Copy command"))
                    .child(row().child(link("guide", "Installation guide", guide.into())))
            }
            Some(Stage::Starting) => {
                head(cancel()).child(words("Opening the sign-in page".into(), MUTED))
            }
            Some(Stage::Waiting { url, code }) => head(cancel())
                .child(words(
                    if code.is_some() {
                        "Confirm this code in your browser."
                    } else {
                        "Continue in your browser."
                    }
                    .into(),
                    BODY,
                ))
                .children(code.clone().map(|code| code_box(code, READ, "Copy code")))
                .when(p == Provider::Claude, |el| {
                    el.child(
                        div()
                            .my_1()
                            .rounded(px(8.))
                            .bg(rgb(WELL))
                            .border_1()
                            .border_color(rgb(LINE))
                            .child(
                                Input::new(&self.login_code)
                                    .appearance(false)
                                    .text_size(px(META))
                                    .id("login-code")
                                    .aria_label("Sign-in code"),
                            ),
                    )
                })
                .child(row().child(link("page", "Open the page again", url.clone()))),
            Some(Stage::Failed(error)) => head(cancel())
                .child(words(error.clone(), WARN))
                .child(row().child(connect("Try again"))),
            None => {
                let reason = match &access {
                    Access::SignedOut(reason) => reason.clone(),
                    Access::Trouble(reason) => reason.chars().take(200).collect(),
                    _ => plan(p).into(),
                };
                let color = if matches!(access, Access::Trouble(_)) {
                    AMBER
                } else {
                    MUTED
                };
                head(connect("Connect")).child(words(reason, color))
            }
        }
    }
    /// Whether this account shows its usage, or how to connect it.
    pub(super) fn linked(&self, p: Provider, cx: &App) -> bool {
        cx.try_global::<Logins>()
            .is_none_or(|l| l.stage(p).is_none())
            && !models::access(p, cx).closed()
            && !(p == Provider::OpenCode && models::access(p, cx) != Access::Ready)
    }
}
