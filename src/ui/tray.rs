use super::brand;
use gpui::{AnyWindowHandle, App, AppContext};
use ksni::{TrayMethods, menu::StandardItem};

enum Command {
    Show,
    Quit,
}

struct Tray {
    commands: async_channel::Sender<Command>,
    icons: Vec<ksni::Icon>,
}

fn icon(size: u32) -> ksni::Icon {
    let mut data = brand::raster(size).into_raw();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1); // StatusNotifierItem uses network-order ARGB.
    }
    ksni::Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        brand::ID.into()
    }

    fn title(&self) -> String {
        "Mark".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.title(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }

    fn activate(&mut self, _: i32, _: i32, _: Option<String>) {
        let _ = self.commands.try_send(Command::Show);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Show Mark".into(),
                activate: Box::new(|tray: &mut Self, _| {
                    let _ = tray.commands.try_send(Command::Show);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit Mark".into(),
                activate: Box::new(|tray: &mut Self, _| {
                    let _ = tray.commands.try_send(Command::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub(super) fn start(window: AnyWindowHandle, cx: &mut App) {
    let (commands, events) = async_channel::unbounded();
    let registration = cx.background_spawn(async move {
        let icons = [16, 22, 24, 32, 44, 48, 64].map(icon).into();
        Tray { commands, icons }
            .assume_sni_available(true)
            .spawn()
            .await
    });
    cx.spawn(async move |cx| {
        let tray = match registration.await {
            Ok(tray) => tray,
            Err(error) => {
                eprintln!("Mark tray unavailable: {error}");
                return;
            }
        };
        cx.update(|cx| cx.on_app_quit(move |_| tray.shutdown()).detach());
        while let Ok(command) = events.recv().await {
            if cx
                .update_window(window, |_, window, _| match command {
                    Command::Show => window.activate_window(),
                    Command::Quit => window.remove_window(),
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

#[test]
fn visor_preserves_transparency_and_colors_at_panel_sizes() {
    for size in [16, 22, 26, 33, 48, 52, 96, 128] {
        let icon = icon(size);
        assert_eq!(icon.data.len(), (size * size * 4) as usize);
        assert_eq!(&icon.data[..4], &[0; 4]);
        let mut pixels = icon.data.as_chunks::<4>().0.iter();
        assert!(pixels.clone().any(|p| (1..255).contains(&p[0])));
        assert!(pixels.clone().any(|p| *p == [255, 248, 71, 56]));
        assert!(pixels.clone().any(|p| *p == [255, 255, 203, 112]));
        assert!(pixels.any(|p| p[0] > 100 && p[3] > p[1]));
    }
}
