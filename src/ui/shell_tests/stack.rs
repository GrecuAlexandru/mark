//! Stress the controls that must remain reachable during a busy turn.
use super::local::{SIZES, crew_panel};
use super::*;
use crate::flow::ChildTarget;
use gpui::test::TestEventExt;

const REPLY: &str = "Check the dialog again before finishing.
Keep existing shortcuts.
Test focus after the transition.
Tab forward and backward.
Include a disabled button.
Test a second invocation.
Cover cancellation.
Try a nested menu.
Report any skipped tests.
Keep the checkout unchanged.";

#[::core::prelude::v1::test]
fn gallery_local_stacked_approval_keeps_decisions_and_stop_reachable() {
    for (width, height) in SIZES {
        let mut stage = Stage::new(width, height, false);
        let chat = stage.chat;
        let target = ChildTarget {
            epoch: uuid::Uuid::new_v4(),
            thread: "escape-tests".into(),
            turn: "turn-1".into(),
            direct: true,
        };
        let mut panel = crew_panel(&stage, &target);
        panel.pending = Some(
            "After the current turn, report results for each case.\nOpen\nClose\nEscape\nReturn\nTab\nShift+Tab\nArrow keys"
                .into(),
        );
        panel.scheduled = true;
        stage.send(chat, panel.clone());
        stage.act(|w, cx| w.click(format!("thread-agent-{chat}-1"), cx));
        stage.act(|w, cx| w.click("queued-message", cx));
        stage.act(|w, cx| w.press("ctrl-l", cx));
        stage.paste(REPLY);
        stage.with(|w, _| {
            // While steering is available the parent Stop sits beside Send.
            assert_eq!(w.find("stop-agent").label(), Some("Stop entire turn"));
        });

        let question = "Run these checks in the current checkout?\n\
            pnpm test dialog\n\
            pnpm test menu\n\
            pnpm test keyboard\n\
            pnpm test overlay\n\
            pnpm test transition\n\
            pnpm test focus\n\
            pnpm test navigation\n\
            pnpm test escape\n\
            pnpm test tab-order";
        panel.tickets = vec![
            ("nested".into(), question.into()),
            ("menu".into(), question.into()),
        ];
        panel.approval = Some(("first".into(), question.into()));
        stage.send(chat, panel.clone());
        stage.local_shot(
            "54-stacked-approval",
            &[
                "approval",
                "approval-question",
                "permission-more",
                "deny",
                "approve",
                "queued-text",
                "stop-child",
                "stop-agent",
                "composer",
            ],
        );
        assert_eq!(stage.reply_text(), REPLY);
        let press = stage.with(|w, _| {
            assert_eq!(w.find("stop-child").label(), Some("Stop child"));
            assert_eq!(w.find("stop-agent").label(), Some("Stop entire turn"));
            assert!(w.find("approval").bounds().top() > px(chrome::HEIGHT));
            assert!(w.find("approval").bounds().bottom() <= w.find("composer").bounds().top());
            w.find("approve").bounds().center()
        });
        let top = stage.with(|w, _| w.find("approval-copy").bounds().top());
        stage.act(|w, cx| {
            w.scroll(
                "approval-question",
                ScrollDelta::Pixels(point(px(0.), px(-70.))),
                cx,
            );
        });
        assert!(stage.with(|w, _| w.find("approval-copy").bounds().top()) < top);
        stage.act(|w, cx| {
            w.pointer_move(press, None, cx);
            w.pointer_down(press, MouseButton::Left, cx);
        });
        // The provider withdrew the first ticket while the pointer was down.
        // A second agent asks the same question at the same screen location.
        panel.tickets.remove(0);
        panel.approval = Some(("second".into(), question.into()));
        stage.send(chat, panel.clone());
        stage.act(|w, cx| {
            assert_eq!(w.find("approve").bounds().center(), press);
            assert_eq!(w.find("approval-copy").bounds().top(), top);
            w.pointer_up(press, MouseButton::Left, cx);
        });
        assert!(stage.commands().is_empty());
        stage.act(|w, cx| w.click("deny", cx));
        assert_eq!(stage.one_action(), Action::Decide("second".into(), false));
        stage.act(|w, cx| w.click("stop-child", cx));
        assert_eq!(stage.one_action(), Action::Child(target, None));
        stage.act(|w, cx| w.click("stop-agent", cx));
        assert_eq!(stage.one_action(), Action::Stop);
        let other = stage.other;
        if height == 580. {
            assert!(stage.cx.update(|cx| stage.desk.read(cx).composer_rows) < 10);
        }
        stage.act(|w, cx| w.click(("chat-thread", other), cx));
        assert_eq!(stage.cx.update(|cx| stage.desk.read(cx).composer_rows), 10);
        assert!(stage.reply_text().is_empty());
        stage.act(|w, cx| w.click(("chat-thread", chat), cx));
        assert_eq!(stage.reply_text(), REPLY);
        if height == 580. {
            assert!(stage.cx.update(|cx| stage.desk.read(cx).composer_rows) < 10);
        }
        stage.send(chat, stage.finished());
        assert_eq!(stage.reply_text(), REPLY);
        assert_eq!(stage.cx.update(|cx| stage.desk.read(cx).composer_rows), 10);
    }
}
