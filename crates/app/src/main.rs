#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_badge;
mod agent_history;
mod chat;
mod agent_hooks;
mod agents_panel;
mod app_menu;
mod app_view;
mod assets;
#[cfg(test)]
mod build_paths;
mod chat_pane;
mod claude_ctx;
mod claude_images;
mod cli;
mod codex_hooks;
mod colors;
mod context_panel;
mod image_viewer;
mod images_panel;
mod ctx_files;
mod daemon_client;
mod daemon_conn;
mod daemon_host;
mod daemon_restart;
mod diff_view;
mod element;
mod file_doc;
mod files_panel;
mod file_view;
mod fonts;
mod gateway_host;
mod gh_images;
mod gh_markdown;
mod paste_image;
mod phone_cli;
#[cfg(windows)]
mod phone_firewall;
mod phone_settings;
mod quick_command_dialogs;
mod quick_commands;
mod handoff;
mod handoff_dialog;
mod git_panel;
mod group_dialogs;
mod groups;
mod i18n;
mod issues_panel;
mod issues_store;
mod input;
mod shortcuts;
mod spin;
mod link_menu;
mod links;
mod login_env;
mod path_links;
mod new_tab_menu;
mod notes_store;
mod notifications;
mod notify;
mod omp_hooks;
mod orch_banner;
mod orch_cli;
mod orch_skill;
mod orch_watch;
mod os;
mod pane_chrome;
mod pr_store;
mod resource_usage;
mod settings;
mod session;
mod settings_dialog;
mod sidebar;
mod single_instance;
mod split_drag;
mod subagent_activity;
mod tab_bar;
mod terminal_layout;
mod terminal_migration;
mod term_images;
mod term_settings;
mod theme;
mod tray;
mod update_dialog;
mod update_status;
mod updater;
mod usage_bar;
mod view;
mod sys_notify;
mod win_caret;
mod win_flash;
mod win_show;
mod win_shutdown;
mod win_toast;
mod workspace;
mod workspace_tabs;
mod worktree_dialogs;
mod worktree_from_pr;
pub mod worktree_visibility;

use gpui_kit::{
    AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

use crate::app_view::AppView;
use crate::session::{Rect, Session};
use crate::single_instance::Acquire;
use crate::tray::UiEvent;

/// Window title: `Sich 1.2.3`, with a `-dev` suffix for non-release builds.
fn window_title(version: &str, official: bool) -> String {
    if official { format!("Sich {version}") } else { format!("Sich {version}-dev") }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `sich hook <agent>` runs on every agent hook event: dispatch before any other init. It
    // never returns (always exits 0, prints nothing).
    if args.first().is_some_and(|a| a == "hook") {
        sich_hooks::hook_main(args.get(1).map_or("", String::as_str));
    }
    if args.first().is_some_and(|a| a == "statusline") {
        std::process::exit(sich_hooks::statusline::run(&args[1..]));
    }
    // `sich orch <cmd>`: the orchestration CLI. Runs in place, never starts the GUI.
    if args.first().is_some_and(|a| a == "orch") {
        std::process::exit(orch_cli::run(&args[1..]));
    }
    // The GUI runs from a private copy so rebuilding the user-facing exe never hits a lock.
    let _ = daemon_host::launcher_exe(); // pin the path before an update can rename the exe
    if daemon_host::relocate_gui(&args) {
        return Ok(());
    }
    // Inside a Sich terminal `SICH_SOCKET` names that terminal's own generation: use its base.
    let socket = sich_daemon::socket_name_from_env();
    let socket = sich_daemon::generation::base_for(&socket, &sich_daemon::generation::entries()).to_owned();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => run_ui(socket, false),
        ["--takeover"] => run_ui(socket, true),
        ["daemon"] => cli::run_daemon(&socket),
        ["daemon", "start"] => cli::start_daemon(&socket),
        ["daemon", "stop"] => cli::stop_daemon(&socket),
        ["gateway"] => cli::run_gateway(&socket, false),
        ["gateway", "--takeover"] => cli::run_gateway(&socket, true),
        ["phone", rest @ ..] => {
            let rest: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
            std::process::exit(phone_cli::run(&socket, &rest))
        }
        _ => {
            eprintln!("usage: sich [daemon [start|stop] | gateway [--takeover] | phone <cmd> | orch <cmd>]");
            std::process::exit(2);
        }
    }
}

fn run_ui(socket: String, force_takeover: bool) -> anyhow::Result<()> {
    // macOS Finder/Dock launch: import the login-shell env while still single-threaded (before
    // any thread, the tokio runtime or the daemon). Logged after tracing is initialised below.
    let login_env_warning = login_env::import_if_needed();
    win_shutdown::install();
    // Pasted clipboard images are temporary: drop old ones in the background.
    std::thread::spawn(|| {
        paste_image::prune(&paste_image::paste_dir(), std::time::SystemTime::now(), paste_image::MAX_AGE);
    });
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
    if let Some(w) = login_env_warning {
        tracing::warn!("{w}");
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();
    let (events_tx, events_rx) = futures::channel::mpsc::unbounded::<UiEvent>();
    match rt.block_on(single_instance::acquire(&socket, sich_app::build_id(), force_takeover)) {
        Acquire::AlreadyRunning => return Ok(()),
        Acquire::Primary(listener) => {
            let tx = events_tx.clone();
            handle.spawn(single_instance::serve(listener, sich_app::build_id(), move |event| {
                let _ = tx.unbounded_send(event);
            }));
        }
        Acquire::Unavailable => {}
    }
    let session = Session::load();

    let application = gpui_kit::application().with_assets(crate::assets::AppAssets);
    // Dock icon click while the window is hidden brings it back.
    #[cfg(target_os = "macos")]
    {
        let tx = events_tx.clone();
        application.on_reopen(move |_| {
            let _ = tx.unbounded_send(UiEvent::Show);
        });
    }
    let menu_tx = events_tx.clone();
    application.run(move |cx| {
        gpui_kit::init(cx);
        app_menu::init(menu_tx, cx);
        term_settings::init(cx);
        settings::init(cx);
        gh_images::init(cx);
        app_menu::install(settings::language(cx), cx);
        theme::apply(cx);
        agent_hooks::startup(cx);
        codex_hooks::startup(cx);
        omp_hooks::startup(cx);
        orch_skill::startup(cx);
        phone_settings::startup(handle.clone(), socket.clone(), cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let platform_displays = cx.displays();
        let display_keys: Vec<Option<u64>> = platform_displays
            .iter()
            .map(|d| d.uuid().ok().map(|u| session::display_key(u.as_u128())))
            .collect();
        let displays: Vec<Rect> = platform_displays
            .iter()
            .map(|d| {
                let b = d.bounds();
                Rect {
                    x: f32::from(b.origin.x),
                    y: f32::from(b.origin.y),
                    w: f32::from(b.size.width),
                    h: f32::from(b.size.height),
                }
            })
            .collect();
        let placement = session::window_placement_on(
            session.as_ref().and_then(|s| s.window.as_ref()),
            &displays,
            &display_keys,
        );
        let win_size = size(px(placement.width), px(placement.height));
        let bounds = match placement.origin {
            Some((x, y)) => Bounds { origin: point(px(x), px(y)), size: win_size },
            None => Bounds::centered(None, win_size, cx),
        };
        let options = WindowOptions {
            window_bounds: Some(if placement.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }),
            // Open on the monitor the window was saved on: with no display id gpui assumes the
            // primary one, and rejects a position that lies on any other monitor.
            display_id: placement.display.map(|i| platform_displays[i].id()),
            titlebar: Some(TitlebarOptions {
                title: Some(window_title(env!("CARGO_PKG_VERSION"), updater::OFFICIAL).into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| {
                let mut view = AppView::new(handle, socket, (events_tx, events_rx), session, cx);
                view.watch_window(window, cx);
                view
            })
        })
        .expect("failed to open window");
        cx.activate(true);
    });

    drop(rt);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::window_title;

    #[test]
    fn window_title_has_version_and_dev_suffix() {
        assert_eq!(window_title("0.1.2", true), "Sich 0.1.2");
        assert_eq!(window_title("0.1.2", false), "Sich 0.1.2-dev");
    }
}
