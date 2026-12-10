//! Menu-bar / system-tray icon. The server runs on its own threads; this owns the main
//! thread, as the platform toolkits require.

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

/// A small wing-shaped glyph, drawn here so no image file has to ship.
fn icon() -> Icon {
    const N: u32 = 32;
    let mut px = vec![0u8; (N * N * 4) as usize];
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 / N as f32, y as f32 / N as f32);
            // three swept feathers
            let on = (0..3).any(|k| {
                let o = k as f32 * 0.22;
                let top = 0.12 + o + (fx - 0.1) * 0.55;
                fx > 0.1 && fx < 0.92 - o * 0.6 && fy > top && fy < top + 0.14
            }) || (fx > 0.08 && fx < 0.2 && fy > 0.12 && fy < 0.9);
            if on {
                let i = ((y * N + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    Icon::from_rgba(px, N, N).expect("icon")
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
