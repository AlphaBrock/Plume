#![cfg(target_os = "windows")]

mod clipboard;
mod destination_list;
mod dialog;
mod direct_manipulation;
mod direct_write;
mod dispatcher;
mod display;
mod events;
mod frame_pacing;
mod glyph_outline;
mod graphics;
mod keyboard;
mod platform;
mod system_notifications;
mod system_settings;
mod util;
mod vsync;
mod window;
mod wrapper;

pub(crate) use clipboard::*;
pub(crate) use destination_list::*;
pub(crate) use direct_write::*;
pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use events::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use system_notifications::*;
pub(crate) use system_settings::*;
pub(crate) use util::*;
pub(crate) use vsync::*;
pub(crate) use window::*;
pub(crate) use wrapper::*;

pub use frame_pacing::{WindowSight, window_sight};
#[cfg(feature = "d3d11")]
pub use gpui_renderer_d3d11::{LiveImage, RoundedCorners, forget_rounded_image, round_image};
pub use platform::WindowsPlatform;
pub use util::set_ui_scale_spec;
pub use window::{suspend_window_gpu_for_minimize, trim_window_gpu_memory};

pub(crate) use windows::Win32::Foundation::HWND;
