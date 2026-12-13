//! Menu-bar / system-tray icon. The server runs on its own threads; this owns the main
//! thread, as the platform toolkits require.

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

/// The logo's mark, filled in so it holds its shape at tray size (made from the logo by
/// packaging/branding/make.py). On a Mac it is a black template that the menu bar
/// recolours; on Windows it is the small app icon, which shows on a light or dark taskbar.
fn icon() -> Icon {
    #[cfg(target_os = "macos")]
    let (px, n) = (include_bytes!("tray/tray-mac.rgba").to_vec(), 44);
    #[cfg(not(target_os = "macos"))]
    let (px, n) = (include_bytes!("tray/tray-win.rgba").to_vec(), 32);
    Icon::from_rgba(px, n, n).expect("icon")
}

pub fn run(url: String) -> ! {
    let mut builder = EventLoopBuilder::<MenuEvent>::with_user_event();
    let mut event_loop = builder.build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let _ = &mut event_loop;
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
        let _ = proxy.send_event(e);
    })));

    let open_item = MenuItem::new("Open Wyvern", true, None);
    let addr_item = MenuItem::new(url.clone(), false, None);
    let quit_item = MenuItem::new("Quit Wyvern", true, None);
    let menu = Menu::new();
    let _ = menu.append_items(&[&open_item, &addr_item, &PredefinedMenuItem::separator(), &quit_item]);
    let (open_id, quit_id) = (open_item.id().clone(), quit_item.id().clone());
    let mut tray = None;

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            // The icon has to be made once the loop is running, or macOS drops it.
            Event::NewEvents(StartCause::Init) => {
                let b = TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_tooltip("Wyvern");
                #[cfg(target_os = "macos")]
                let b = b.with_icon_templated(icon());
                #[cfg(not(target_os = "macos"))]
                let b = b.with_icon(icon());
                match b.build() {
                    Ok(t) => tray = Some(t),
                    Err(e) => eprintln!("no tray icon: {e}"),
                }
            }
            Event::UserEvent(e) => {
                if e.id == open_id {
                    let _ = open::that(&url);
                } else if e.id == quit_id {
                    tray.take();
                    std::process::exit(0);
                }
            }
            _ => {}
        }
    })
}
