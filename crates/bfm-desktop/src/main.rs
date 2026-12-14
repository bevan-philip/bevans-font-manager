// Release builds on Windows are a GUI program: no console window. Debug builds
// keep the console of the shell that started them and never hide it.
#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use std::path::PathBuf;

use bfm_core::db;
use bfm_desktop::app::{self, AppView};
use bfm_desktop::appearance;
use bfm_desktop::worker::{Library, Workers};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::*;

const TITLE: &str = "Bevan's Font Manager";

/// `-db <path>` (also `--db`, `-db=<path>`); the default is `./fonts.db`,
/// relative to the working directory.
fn database_path(args: impl Iterator<Item = String>) -> Result<PathBuf, String> {
    let mut args = args.peekable();
    let mut path = PathBuf::from(db::DEFAULT_PATH);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-db" | "--db" => {
                path = args.next().ok_or("-db needs a path")?.into();
            }
            other => match other
                .strip_prefix("-db=")
                .or_else(|| other.strip_prefix("--db="))
            {
                Some(value) => path = value.into(),
                None => {
                    return Err(format!(
                        "unknown argument {other:?}; usage: bfm-desktop [-db <path>]"
                    ));
                }
            },
        }
    }
    Ok(path)
}

fn window_options(title: &str, size: Size<Pixels>, cx: &App) -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_string().into()),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        app_id: Some("bevans-font-manager".into()),
        ..Default::default()
    }
}

/// Shown instead of the library when it cannot be opened; closing it quits.
struct StartupError(SharedString);

impl Render for StartupError {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .size_full()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .child("Cannot open font library"),
            )
            .child(div().flex_1().text_sm().child(self.0.clone()))
            .child(
                Button::new("quit")
                    .primary()
                    .label("Quit")
                    .on_click(|_, _, cx| cx.quit()),
            )
    }
}

fn main() {
    let opened = database_path(std::env::args().skip(1)).and_then(|path| {
        // SQLite's message already names the file.
        db::open(&path).map_err(|e| e.to_string())
    });
    let library = opened.map(|opened| Library::new(opened.database));
    let workers = Workers::default();
    let (app_library, app_workers) = (library.clone(), workers.clone());
    gpui_kit::application()
        .with_assets(bfm_desktop::assets::AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            app::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            match app_library {
                Ok(library) => {
                    let options = window_options(TITLE, size(px(1120.), px(760.)), cx);
                    // The window opens asynchronously; the app is no use without
                    // it, so failing is fatal.
                    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                        cx.new(|cx| {
                            AppView::new(
                                library,
                                app_workers,
                                appearance::Store::system(),
                                window,
                                cx,
                            )
                        })
                    });
                    cx.spawn(async move |_| {
                        opened.await.expect("failed to open the main window");
                    })
                    .detach();
                }
                Err(message) => {
                    let appearance = appearance::Store::system().load();
                    let system = cx.window_appearance();
                    Theme::change(appearance.mode(system), None, cx);
                    let options =
                        window_options("Cannot open font library", size(px(640.), px(320.)), cx);
                    let opened = gpui_kit::open_window(options, cx, move |_, cx| {
                        cx.new(|_| StartupError(message.into()))
                    });
                    cx.spawn(async move |_| {
                        opened.await.expect("failed to open the error window");
                    })
                    .detach();
                }
            }
            cx.activate(true);
        });

    // The window has closed: wait for workers, then close the connection.
    workers.shutdown();
    if let Ok(library) = library {
        library.close();
    }
}
