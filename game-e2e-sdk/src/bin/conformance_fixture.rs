use std::{env, thread, time::Duration};

fn main() {
    match env::args().nth(1).as_deref() {
        Some("sleep") => thread::sleep(Duration::from_secs(30)),
        Some("fail") => std::process::exit(23),
        _ => {}
    }
}
