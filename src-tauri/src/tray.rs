//! 系统托盘：左键单击唤起主窗口；菜单：显示 / 退出。

use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager,
};

pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    // 用普通 MenuItem，**别换成 IconMenuItem**：菜单项左侧那条留白确实是系统
    // 给图标/勾选预留的栏位，但拿图标去填的代价是整个菜单掉进 Windows 的旧版
    // （非主题化）绘制路径——muda 的 to_hbitmap() 造的是 BI_RGB 的 DIB、没做
    // alpha 预乘，配上 MIIM_BITMAP/hbmpItem 后系统就不按主题化 metrics 排版了，
    // 表现为字号变小、项间距被压扁、更难点中（2026-09-08 实测退回）。
    // 留白不好看，但比一个又小又挤的菜单好。要既有图标又保住 metrics 只能自绘
    // 菜单（WM_MEASUREITEM/WM_DRAWITEM），为两个菜单项不值当。
    // 普通 MenuItem 保留 Windows 主题化绘制路径；通过尾部留白扩大横向点击区域，
    // 再用分隔线拉开两个选项，避免两个操作挤在一起。
    let show = MenuItem::with_id(app, "show", "显示主窗口  ", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "退出  ", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &separator, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("蓝奏云优享版")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "quit" => {
                // 退出前先把日志缓冲区冲刷落盘（L20），再结束进程
                crate::logging::flush();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}