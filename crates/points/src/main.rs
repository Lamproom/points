//! `points`: the audio routing daemon, the CLI and the waybar module.

mod cli;
mod daemon;
mod hardware;
mod hypr;
mod notify;
mod peers;
mod presence;
mod pw;
mod watch;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `points ls | head` should end quietly. The daemon keeps Rust's
    // ignored SIGPIPE: a drawer or bar that goes away must not kill it.
    if !matches!(args.first().map(String::as_str), Some("daemon")) {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let code = match cli::run(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("points: {e:#}");
            1
        }
    };
    std::process::exit(code);
}
