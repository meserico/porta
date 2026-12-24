#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Porta: a network file browser for servers, object storage and cloud drives.

mod app;
mod editor;
mod installer;
mod instance;
mod session;
#[cfg(target_os = "linux")]
mod shadow;
mod settings;
#[cfg(debug_assertions)]
mod shots;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Several TLS stacks are linked in; all of them share this implementation.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    // Timers and sockets created on the interface thread belong to the runtime too.
    let context = runtime.enter();
    select_backend()?;
    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id("com.meserico.porta")?; // names the desktop file, for the icon in the dock
    let result = app::run(runtime.handle().clone());
    // Dropping the running transfers removes their partial files.
    drop(context);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}

fn select_backend() -> Result<(), slint::PlatformError> {
    let mut selector = slint::BackendSelector::new().backend_name("winit".into());
    if std::env::var_os("SLINT_BACKEND").is_none() {
        #[cfg(not(target_os = "linux"))]
        let renderer = "skia";
        #[cfg(target_os = "linux")]
        let renderer = renderer();
        selector = selector.renderer_name(renderer.into());
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
        use slint::winit_030::winit::{event_loop::EventLoop, platform::x11::EventLoopBuilderExtX11};
        // Only the X11 backend of winit receives files dragged from other applications.
        let mut builder = EventLoop::with_user_event();
        builder.with_x11();
        selector = selector.with_winit_event_loop_builder(builder);
    }
    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
        // Native traffic lights on top of Porta's own title bar.
        selector = selector.with_winit_window_attributes_hook(|a| a.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true));
    }
    #[cfg(windows)]
    {
        use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
        // A window without the system title bar loses its shadow unless it asks for one.
        selector = selector.with_winit_window_attributes_hook(|a| a.with_undecorated_shadow(true));
    }
    selector.select()
}

/// Skia prefers Vulkan, even one that only emulates a graphics card; with that of Ubuntu 22.04 the
/// window stays black. Porta uses Vulkan only on a real card.
#[cfg(target_os = "linux")]
fn renderer() -> &'static str {
    let card = std::fs::read_dir("/dev/dri").is_ok_and(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("renderD")));
    match card {
        false => "skia-software",
        true if has_vulkan_card().unwrap_or(false) => "skia",
        true => "skia-opengl",
    }
}

#[cfg(target_os = "linux")]
fn has_vulkan_card() -> Result<bool, Box<dyn std::error::Error>> {
    use ash::vk;
    // SAFETY: plain calls into the Vulkan loader; the instance is destroyed after its last use.
    unsafe {
        let entry = ash::Entry::load()?;
        let instance = entry.create_instance(&vk::InstanceCreateInfo::default(), None)?;
        let found = instance
            .enumerate_physical_devices()
            .map(|all| all.into_iter().any(|d| instance.get_physical_device_properties(d).device_type != vk::PhysicalDeviceType::CPU));
        instance.destroy_instance(None);
        Ok(found?)
    }
}
