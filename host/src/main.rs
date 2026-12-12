use host::HostEvent;

fn main() {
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
    let opts = host::HostOptions { device_name: host::device_name(), password: None, require_approval: false, server };
    let host = host::Host::start(host::DEFAULT_PORT, opts, |ev| match ev {
        HostEvent::Connected { name, ip, via } => {
            println!(">>> {name} ({ip}, {via:?}) CONNECTED - your screen is being shared and controlled")
        }
        HostEvent::Disconnected => println!(">>> remote viewer disconnected"),
        HostEvent::Chat { text } => println!("[chat] {text}"),
        HostEvent::File { name, path, size } => println!("[file] {name} ({size} bytes) saved to {path}"),
        HostEvent::Online { state, id, error } => {
            println!("[internet] {state:?} id={} {}", id.as_deref().unwrap_or("-"), error.as_deref().unwrap_or(""))
        }
        HostEvent::Request { .. } => {} // never: require_approval is off
    })
    .unwrap_or_else(|e| panic!("{e}"));
    println!("Host ready. On the controller PC open the link for the network it shares with this PC:\n");
    for ip in &host.addresses {
        println!("  http://{ip}:{}/?token={}", host.port, host.token);
    }
    println!("\n  (same PC test: http://localhost:{}/?token={})\n", host.port, host.token);
    println!("Session code (also for internet connects by ID): {}", host.token);
    println!("Anyone with this code can control this PC. Ctrl+C to stop.");
    loop {
        std::thread::park();
    }
}
