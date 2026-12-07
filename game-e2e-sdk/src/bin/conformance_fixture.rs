use std::{env, fs, process::Command, thread, time::Duration};

fn main() {
    let mut args = env::args().skip(1);

    match args.next().as_deref() {
        Some("sleep") => thread::sleep(Duration::from_secs(30)),
        Some("fail") => std::process::exit(23),
        Some("write-marker-after-delay") => {
            let marker = args.next().expect("marker path required");
            thread::sleep(Duration::from_secs(1));
            fs::write(marker, b"survived").expect("failed to write descendant marker");
        }
        Some("spawn-descendant-and-exit") => {
            let marker = args.next().expect("marker path required");
            let executable = env::current_exe().expect("failed to resolve fixture executable");
            let child = Command::new(executable)
                .arg("write-marker-after-delay")
                .arg(marker)
                .spawn()
                .expect("failed to spawn descendant");
            drop(child);
        }
        _ => {}
    }
}
