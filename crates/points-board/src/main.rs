//! `points-board`: Points' drawer and its volume pop-up. One GTK process
//! draws both, from the daemon's snapshots: the drawer from the bar like
//! every Lamproom drawer, the pop-up at the bottom of the screen.

#![cfg_attr(not(target_os = "linux"), allow(unused))]

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("points-board is the Linux (Wayland layer-shell) drawer and pop-up");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod drawer;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod osd;
#[cfg(target_os = "linux")]
mod studio;

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    linux::main()
}
