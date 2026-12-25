#![cfg_attr(windows, windows_subsystem = "windows")]

mod billing;
mod config;
mod desktop;
mod platform;
mod pricing;
mod proxy;
mod server;

fn main() {
    #[cfg(windows)]
    if std::env::args().skip(1).any(|arg| {
        matches!(
            arg.as_str(),
            "--serve"
                | "--stop"
                | "--data-dir"
                | "--reload-pricing"
                | "--help"
                | "-h"
                | "--version"
                | "-V"
        )
    }) {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: This Win32 call has no pointer parameters; detached services may have no parent console.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    if let Err(error) = platform::run() {
        eprintln!("Vulcan Token Router: {error:#}");
        std::process::exit(1);
    }
}
