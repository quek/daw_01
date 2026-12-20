//! editor_shell を daw_plugin_host 抜きで動かす試験用の器 (`make test-wayland` と手での確認用)。
//! wl-shell を起こし、`READY :N` を stdout に書いてから、残りの引数のコマンドを `DISPLAY=:N` で走らせる。
//! コマンドが終わったら wl-shell を止め、コマンドの終了コードで終わる。
//!
//! ```text
//! es_harness -- <command> [args...]
//! ```

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::main());
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::time::Duration;

    use editor_shell::{ShellEvent, prepare};

    pub fn main() -> i32 {
        let cmd: Vec<String> = std::env::args().skip_while(|a| a != "--").skip(1).collect();
        if cmd.is_empty() {
            eprintln!("usage: es_harness -- <command> [args...]");
            return 2;
        }
        tracing_init();
        let prepared = match prepare(std::env::var_os("DAW01_XWAYLAND").map(Into::into)) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("editor_shell を使えない: {e}");
                return 3;
            }
        };
        let n = prepared.display_number();
        // SAFETY: ここまでスレッドは main 1 本だけ (§13.4 の 4)。
        unsafe { std::env::set_var("DISPLAY", format!(":{n}")) };
        let shell = match prepared.spawn(Box::new(|| {})) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("wl-shell を起こせない: {e}");
                return 3;
            }
        };
        match shell.recv_timeout(Duration::from_secs(3)) {
            Some(ShellEvent::Ready) => {}
            other => {
                eprintln!("wl-shell が Ready にならない: {other:?}");
                return 3;
            }
        }
        println!("READY :{n}");
        let _ = std::io::stdout().flush();
        let status = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status();
        if let Some(ShellEvent::Exited { reason }) = shell.try_recv() {
            eprintln!("wl-shell が先に終わった: {reason:?}");
            return 4;
        }
        shell.shutdown();
        match status {
            Ok(s) => s.code().unwrap_or(1),
            Err(e) => {
                eprintln!("{}: {e}", cmd[0]);
                127
            }
        }
    }

    fn tracing_init() {
        use tracing_subscriber::EnvFilter;
        let filter = EnvFilter::try_from_env("ES_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .try_init();
    }
}
