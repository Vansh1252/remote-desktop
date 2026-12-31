use host::HostEvent;

/// Engine logs to stderr: ours from Info, the libraries' (webrtc-rs is chatty) from Warn.
struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn || m.target().starts_with("host")
    }

    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("[{} {}] {}", r.level(), r.target(), r.args());
        }
    }

    fn flush(&self) {}
}

fn main() {
    _ = log::set_logger(&Stderr).map(|()| log::set_max_level(log::LevelFilter::Info));
    // `--server <url>`: also register with a connection server (§5) and print this PC's ID.
    let mut args = std::env::args().skip(1);
    let mut server = None;
    while let Some(a) = args.next() {
        match (a.as_str(), args.next()) {
            ("--server", Some(url)) => server = Some(url),
            _ => {
                eprintln!("usage: host [--server <url>]");
                std::process::exit(2);
            }
        }
    }
    let opts = host::HostOptions {
        device_name: host::device_name(),
        password: None,
        require_approval: false,
        server,
        account: None,
    };
    let host = host::Host::start(host::DEFAULT_PORT, opts, host::Perms::default(), |ev| match ev {
        HostEvent::Connected { name, ip, via } => {
            println!(">>> {name} ({ip}, {via:?}) CONNECTED - your screen is being shared and controlled")
        }
        HostEvent::Disconnected => println!(">>> remote viewer disconnected"),
        HostEvent::Chat { text } => println!("[chat] {text}"),
        HostEvent::File { name, path, size } => println!("[file] {name} ({size} bytes) saved to {path}"),
        HostEvent::Online { state, id, error } => {
            println!("[internet] {state:?} id={} {}", id.as_deref().unwrap_or("-"), error.as_deref().unwrap_or(""))
        }
        HostEvent::WrongSecrets { count, passwords_paused } => {
            println!(
                ">>> {count} wrong codes/passwords in the last minute{}",
                if passwords_paused { " (passwords paused)" } else { "" }
            )
        }
        HostEvent::Stopped => {
            println!(">>> your desktop ended screen sharing (its Stop button, or the screen was locked)");
            std::process::exit(0);
        }
        // Never: require_approval is off.
        HostEvent::Request { .. } | HostEvent::RequestClosed => {}
    })
    .unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    println!("Host ready. On the controller PC open the link for the network it shares with this PC:\n");
    for ip in &host.addresses {
        println!("  http://{ip}:{}/#token={}", host.port, host.token());
    }
    if host.addresses.is_empty() {
        println!("  http://<this-pc-ip>:{}/#token={}  (no LAN address found)", host.port, host.token());
    }
    println!("\n  (same PC test: http://localhost:{}/#token={})\n", host.port, host.token());
    println!("Session code (also for internet connects by ID): {}", host.token());
    println!("Anyone with this code can control this PC. Ctrl+C to stop.");
    // The code is replaced after each session it let in (§1.1): show the new one.
    let mut shown = host.token();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if host.token() != shown {
            shown = host.token();
            println!("New session code: {shown}");
        }
    }
}
