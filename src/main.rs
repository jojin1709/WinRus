//! WinRus host runner.
//!
//! Modes (Milestone 2 kernel is persistent — it boots, then waits for
//! keyboard/mouse interrupts forever, like a real OS):
//!   (default) / `dev` / `bios`  open a QEMU window and keep it open for
//!                               interactive testing; serial goes to this
//!                               terminal. Close the window or Ctrl+C to stop.
//!   `test2`                     automated proof: headless QEMU driven over
//!                               the HMP monitor (waits for the kernel READY
//!                               line in the serial log, injects keystrokes
//!                               + mouse moves/clicks, screendumps
//!                               proof2.ppm, prints the serial log, quits).
//!   `screenshot`                headless boot, monitor screendump to
//!                               proof.ppm (Milestone 1 visual proof).
//!   `uefi`                      not wired up (needs OVMF firmware).

use std::env;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

fn find_qemu() -> Option<String> {
    if let Ok(p) = env::var("QEMU_BIN") {
        return Some(p);
    }
    // Standard install location first. (The AppData darwinite QEMU copy
    // belongs to another app and is deliberately NOT used.)
    let candidates = [
        r"C:\Program Files\qemu\qemu-system-x86_64.exe",
        r"C:\Program Files (x86)\qemu\qemu-system-x86_64.exe",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return Some(c.to_string());
        }
    }
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let p = dir.join("qemu-system-x86_64.exe");
            if p.exists() {
                return Some(p.display().to_string());
            }
        }
    }
    // QEMU installed by the winget-downloaded installer inside this project.
    if let Ok(exe) = env::current_exe() {
        if let Some(root) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            let p = root.join("tools").join("qemu").join("qemu-system-x86_64.exe");
            if p.exists() {
                return Some(p.display().to_string());
            }
        }
    }
    None
}

fn spawn_qemu(qemu: &str, bios_path: &str, extra: &[&str], piped_stdin: bool) -> std::process::Child {
    let mut cmd = Command::new(qemu);
    for a in extra {
        cmd.arg(a);
    }
    cmd.arg("-drive").arg(format!("format=raw,file={bios_path}"));
    if piped_stdin {
        cmd.stdin(Stdio::piped());
    }
    match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "failed to start '{qemu}': {e}\n\
                 Install QEMU with: winget install -e --id SoftwareFreedomConservancy.QEMU\n\
                 or set QEMU_BIN to qemu-system-x86_64.exe"
            );
            exit(2);
        }
    }
}

fn print_serial_log(path: &Path) {
    println!("--- kernel serial log ({}) ---", path.display());
    match std::fs::read_to_string(path) {
        Ok(s) => print!("{s}"),
        Err(e) => eprintln!("(could not read serial log: {e})"),
    }
}

/// Poll the serial log until the kernel reports READY (interrupts on),
/// so injected input is never sent before the guest is listening.
fn wait_for_ready(log: &Path) -> bool {
    for _ in 0..200 {
        if let Ok(s) = std::fs::read_to_string(log) {
            if s.contains("READY:") {
                return true;
            }
        }
        sleep(Duration::from_millis(200));
    }
    false
}

fn send_line(stdin: &mut std::process::ChildStdin, line: &str, wait_ms: u64) {
    let _ = writeln!(stdin, "{line}");
    let _ = stdin.flush();
    sleep(Duration::from_millis(wait_ms));
}

/// One headless fault-test boot: wait READY, send one key (F10/F11),
/// screendump, quit, then check the serial log for the expected handler line.
fn run_fault_boot(qemu: &str, bios_path: &str, cwd: &Path, key: &str, ppm_name: &str, expect: &str) -> bool {
    let ppm = cwd.join(ppm_name);
    let ppm_arg = ppm.display().to_string().replace('\\', "/");
    let slog = cwd.join("winrus-serial.log");
    let _ = std::fs::remove_file(&slog);
    let _ = std::fs::remove_file(&ppm);
    println!("fault-test({key}): booting {qemu}");
    let serial_arg = format!("file:{}", slog.display());
    let mut child = spawn_qemu(
        qemu,
        bios_path,
        &["-serial", &serial_arg, "-monitor", "stdio", "-display", "none"],
        true,
    );
    let mut stdin = child.stdin.take().expect("qemu stdin");
    let ready = wait_for_ready(&slog);
    sleep(Duration::from_millis(500));
    let _ = writeln!(stdin, "sendkey {key}");
    let _ = stdin.flush();
    sleep(Duration::from_millis(2500));
    let _ = writeln!(stdin, "screendump {ppm_arg}");
    let _ = stdin.flush();
    sleep(Duration::from_millis(800));
    let _ = writeln!(stdin, "quit");
    let _ = stdin.flush();
    drop(stdin);
    let _ = child.wait();
    let log = std::fs::read_to_string(&slog).unwrap_or_default();
    for line in log.lines() {
        if line.contains("EXCEPTION") || line.contains("DOUBLE") || line.contains("TEST") || line.contains("NOTE:") {
            println!("{line}");
        }
    }
    let pass = ready && log.contains(expect);
    println!(
        "fault-test({key}): expect '{expect}' -> {} (screendump {})",
        if pass { "PASS" } else { "FAIL" },
        ppm.display()
    );
    pass
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let prog = args.first().cloned().unwrap_or_else(|| "winrus".into());
    let mode = args.get(1).map(|s| s.to_lowercase());
    match mode.as_deref() {
        None | Some("dev") | Some("bios") | Some("screenshot") | Some("test2") | Some("testfix") | Some("testexc") => {}
        Some("uefi") => {
            eprintln!(
                "UEFI mode is NOT wired up (needs OVMF firmware, not installed).\n\
                 The UEFI image is built at: {}\n\
                 Use the default window mode instead: cargo run",
                env!("UEFI_PATH")
            );
            exit(2);
        }
        Some("-h") | Some("--help") => {
            println!("Usage: {prog} [dev|test2|testfix|testexc|screenshot]");
            println!("  dev (default) - open QEMU window, keep it open for keyboard/mouse testing");
            println!("  test2         - automated proof over QMP: inject keys/mouse, screendump proof2.ppm");
            println!("  screenshot    - headless boot + screendump proof.ppm");
            return;
        }
        Some(other) => {
            eprintln!("unknown argument '{other}'\nUsage: {prog} [dev|test2|screenshot]");
            exit(2);
        }
    }

    let bios_path = env!("BIOS_PATH");
    let qemu = match find_qemu() {
        Some(q) => q,
        None => {
            eprintln!(
                "qemu-system-x86_64 not found (looked in C:\\Program Files\\qemu, PATH, tools\\qemu).\n\
                 Install it with:  winget install -e --id SoftwareFreedomConservancy.QEMU\n\
                 (or set the QEMU_BIN environment variable)"
            );
            exit(2);
        }
    };
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // ------------------------------------------------------------ dev mode
    if matches!(mode.as_deref(), None | Some("dev") | Some("bios")) {
        if mode.as_deref() == Some("bios") {
            println!("(note: 'bios' now opens the interactive window; the Milestone 2 kernel stays running)");
        }
        println!("Opening QEMU window with: {qemu}");
        println!("Image: {bios_path}");
        println!("Close the QEMU window or press Ctrl+C here to stop. Serial output appears below.");
        let mut child = spawn_qemu(&qemu, bios_path, &["-serial", "stdio"], false);
        let status = child.wait().expect("failed to wait on qemu");
        println!("--- QEMU exited ({status}) ---");
        return;
    }

    // --------------------------------------------------------- test2 mode
    if mode.as_deref() == Some("test2") {
        let ppm = cwd.join("proof2.ppm");
        let ppm_arg = ppm.display().to_string().replace('\\', "/");
        let slog = cwd.join("winrus-serial.log");
        let _ = std::fs::remove_file(&slog);
        let _ = std::fs::remove_file(&ppm);
        println!("test2: headless QEMU driven over QMP -> {qemu}");
        let serial_arg = format!("file:{}", slog.display());
        let mut child = spawn_qemu(
            &qemu,
            bios_path,
            &["-serial", &serial_arg, "-monitor", "stdio", "-display", "none"],
            true,
        );
        let mut stdin = child.stdin.take().expect("qemu stdin");
        // (HMP monitor transport: sendkey/mouse_move/mouse_button/screendump)

        if wait_for_ready(&slog) {
            println!("kernel READY seen in serial log; injecting input");
        } else {
            println!("WARNING: READY not seen within 40s; injecting anyway (see serial log)");
        }
        sleep(Duration::from_millis(500));

        let key = |stdin: &mut std::process::ChildStdin, code: &str| {
            let _ = writeln!(stdin, "sendkey {code}");
            let _ = stdin.flush();
            sleep(Duration::from_millis(320));
        };
        // "hello<ENTER>wi" + x + backspace + n  -> lines "hello" / "win" on screen
        for k in ["h", "e", "l", "l", "o", "ret", "w", "i", "x", "backspace", "n"] {
            key(&mut stdin, k);
        }
        // Mouse: relative move, left click, right click, move back.
        let _ = writeln!(stdin, "mouse_move 170 120");
        let _ = stdin.flush();
        sleep(Duration::from_millis(500));
        for state in [1u8, 0, 2, 0] {
            let _ = writeln!(stdin, "mouse_button {state}");
            let _ = stdin.flush();
            sleep(Duration::from_millis(400));
        }
        let _ = writeln!(stdin, "mouse_move -70 -50");
        let _ = stdin.flush();
        sleep(Duration::from_millis(400));
        key(&mut stdin, "z"); // keyboard still alive after mouse input
        sleep(Duration::from_millis(300));
        send_line(&mut stdin, &format!("screendump {ppm_arg}"), 900);
        send_line(&mut stdin, "quit", 100);
        drop(stdin);
        let status = child.wait().expect("failed to wait on qemu");
        print_serial_log(&slog);
        println!(
            "qemu status={status} proof2.ppm exists={} size={}",
            ppm.exists(),
            std::fs::metadata(&ppm).map(|m| m.len()).unwrap_or(0)
        );
        return;
    }

    // --------------------------------------------------------- testfix mode
    if mode.as_deref() == Some("testfix") {
        let ppm = cwd.join("proof-fix.ppm");
        let ppm_arg = ppm.display().to_string().replace('\\', "/");
        let slog = cwd.join("winrus-serial.log");
        let _ = std::fs::remove_file(&slog);
        let _ = std::fs::remove_file(&ppm);
        println!("testfix: punctuation keys + cursor-over-text proof -> {qemu}");
        let serial_arg = format!("file:{}", slog.display());
        let mut child = spawn_qemu(
            &qemu,
            bios_path,
            &["-serial", &serial_arg, "-monitor", "stdio", "-display", "none"],
            true,
        );
        let mut stdin = child.stdin.take().expect("qemu stdin");
        if wait_for_ready(&slog) {
            println!("kernel READY seen; typing punctuation, then moving cursor over the text and away");
        }
        sleep(Duration::from_millis(500));
        for k in [
            "0", "5", "9",
            "minus", "equal", "bracket_left", "bracket_right", "semicolon", "apostrophe",
            "grave", "backslash", "comma", "dot", "slash",
            "shift-1", "shift-2", "shift-minus", "shift-equal", "shift-backslash",
        ] {
            let _ = writeln!(stdin, "sendkey {k}");
            let _ = stdin.flush();
            sleep(Duration::from_millis(320));
        }
        sleep(Duration::from_millis(300));
        // Cursor from center (640,360) onto the typed text (~80,60), then away.
        let _ = writeln!(stdin, "mouse_move -560 -300");
        let _ = stdin.flush();
        sleep(Duration::from_millis(700));
        let _ = writeln!(stdin, "mouse_move 300 250");
        let _ = stdin.flush();
        sleep(Duration::from_millis(600));
        send_line(&mut stdin, &format!("screendump {ppm_arg}"), 900);
        send_line(&mut stdin, "quit", 100);
        drop(stdin);
        let status = child.wait().expect("failed to wait on qemu");
        print_serial_log(&slog);
        println!(
            "qemu status={status} proof-fix.ppm exists={} size={}",
            ppm.exists(),
            std::fs::metadata(&ppm).map(|m| m.len()).unwrap_or(0)
        );
        return;
    }

    // --------------------------------------------------------- testexc mode
    if mode.as_deref() == Some("testexc") {
        println!("testexc: deliberate page fault (F10) then stack overflow (F11)");
        let pf = run_fault_boot(&qemu, bios_path, &cwd, "f10", "proof-pf.ppm", "EXCEPTION PAGE FAULT");
        let df = run_fault_boot(&qemu, bios_path, &cwd, "f11", "proof-df.ppm", "DOUBLE FAULT");
        println!(
            "testexc summary: page-fault={} double-fault={}",
            if pf { "PASS" } else { "FAIL" },
            if df { "PASS" } else { "FAIL" }
        );
        return;
    }

    // ------------------------------------------------------ screenshot mode
    if mode.as_deref() == Some("screenshot") {
        let ppm = cwd.join("proof.ppm");
        let ppm_arg = ppm.display().to_string().replace('\\', "/");
        let slog = cwd.join("winrus-serial.log");
        let _ = std::fs::remove_file(&slog);
        let _ = std::fs::remove_file(&ppm);
        println!("screenshot: headless boot, screendump -> {ppm_arg}");
        let serial_arg = format!("file:{}", slog.display());
        let mut child = spawn_qemu(
            &qemu,
            bios_path,
            &["-serial", &serial_arg, "-monitor", "stdio", "-display", "none"],
            true,
        );
        let mut stdin = child.stdin.take().expect("qemu stdin");
        // Wait until the guest is actually up before dumping (boot ~8s here).
        if wait_for_ready(&slog) {
            println!("kernel READY seen; dumping screendump");
        }
        sleep(Duration::from_millis(500));
        let _ = writeln!(stdin, "screendump {ppm_arg}");
        let _ = stdin.flush();
        sleep(Duration::from_secs(1));
        let _ = writeln!(stdin, "quit");
        let _ = stdin.flush();
        drop(stdin);
        let status = child.wait().expect("failed to wait on qemu");
        print_serial_log(&slog);
        println!(
            "qemu status={status} proof.ppm exists={} size={}",
            ppm.exists(),
            std::fs::metadata(&ppm).map(|m| m.len()).unwrap_or(0)
        );
    }
}
