//! WinRus host runner (Milestone 1).
//!
//! Builds happen in build.rs (disk images). This binary only launches QEMU
//! with the BIOS image. The kernel writes "WinRus" to the serial port and
//! draws it into the BootInfo framebuffer, then writes the QEMU
//! debug-exit port (0xf4) with 0x10, which makes QEMU exit with status 33.
//! A panic writes 0x11 (-> 35). Mode `screenshot` instead dumps the QEMU
//! monitor screendump (proof.ppm) as visual proof of the framebuffer.
//!
//! Honest scope: BIOS boot is wired up and tested. A UEFI image is also
//! built (see UEFI_PATH in build.rs) but this runner does not launch it yet:
//! UEFI needs OVMF firmware, which is not installed on this machine.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const QEMU_EXIT_SUCCESS: i32 = (0x10 << 1) | 1; // 33
const QEMU_EXIT_FAILED: i32 = (0x11 << 1) | 1; // 35

fn find_qemu() -> Option<String> {
    if let Ok(p) = env::var("QEMU_BIN") {
        return Some(p);
    }
    // Standard QEMU install location first. (The AppData darwinite QEMU
    // copy belongs to another app and is deliberately NOT used.)
    let candidates = [
        r"C:\Program Files\qemu\qemu-system-x86_64.exe",
        r"C:\Program Files (x86)\qemu\qemu-system-x86_64.exe",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return Some(c.to_string());
        }
    }
    // Then look for a bare qemu-system-x86_64.exe on PATH.
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let p = dir.join("qemu-system-x86_64.exe");
            if p.exists() {
                return Some(p.display().to_string());
            }
        }
    }
    // Portable QEMU unpacked inside the project: tools\qemu\qemu-system-x86_64.exe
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

fn main() {
    let args: Vec<String> = env::args().collect();
    let prog = args.first().cloned().unwrap_or_else(|| "winrus".into());
    let mode = args.get(1).map(|s| s.to_lowercase());
    match mode.as_deref() {
        None | Some("bios") | Some("screenshot") => {}
        Some("uefi") => {
            eprintln!(
                "UEFI mode is NOT wired up in Milestone 1 (needs OVMF firmware, not installed).\n\
                 The UEFI image is built at: {}\n\
                 Use BIOS mode instead: cargo run -- bios",
                env!("UEFI_PATH")
            );
            exit(2);
        }
        Some("-h") | Some("--help") => {
            println!("Usage: {prog} [bios|screenshot]");
            println!("  bios       - boot the BIOS disk image in QEMU (Milestone 1, prints \"WinRus\")");
            println!("  screenshot - boot without debug-exit, then screendump proof.ppm via QEMU monitor");
            return;
        }
        Some(other) => {
            eprintln!("unknown argument '{other}'\nUsage: {prog} [bios]");
            exit(2);
        }
    }

    let bios_path = env!("BIOS_PATH");
    let qemu = match find_qemu() {
        Some(q) => q,
        None => {
            eprintln!(
                "qemu-system-x86_64 not found.\n\
                 Install it with:  winget install -e --id SoftwareFreedomConservancy.QEMU\n\
                 (or set the QEMU_BIN environment variable to the exe path)"
            );
            exit(2);
        }
    };

    println!("Booting WinRus BIOS image in QEMU: {qemu}");
    println!("Disk image: {bios_path}");
    println!("--- QEMU serial output below ---");

    if mode.as_deref() == Some("screenshot") {
        use std::io::Write as _;
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let ppm = cwd.join("proof.ppm");
        let ppm_arg = ppm.display().to_string().replace('\\', "/");
        let slog = cwd.join("winrus-serial.log");
        let _ = std::fs::remove_file(&slog);
        let _ = std::fs::remove_file(&ppm);
        println!("Screenshot mode: no debug-exit device (kernel draws then halts); screendump -> {ppm_arg}");
        let mut scmd = Command::new(&qemu);
        scmd.arg("-serial")
            .arg(format!("file:{}", slog.display()))
            .arg("-monitor")
            .arg("stdio")
            .arg("-display")
            .arg("none")
            .arg("-drive")
            .arg(format!("format=raw,file={bios_path}"))
            .stdin(std::process::Stdio::piped());
        let mut child = match scmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("failed to start '{qemu}': {e}");
                exit(2);
            }
        };
        let mut stdin = child.stdin.take().expect("qemu stdin");
        std::thread::sleep(std::time::Duration::from_secs(3));
        let _ = writeln!(stdin, "screendump {ppm_arg}");
        let _ = stdin.flush();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let _ = writeln!(stdin, "quit");
        let _ = stdin.flush();
        drop(stdin);
        let status = child.wait().expect("wait on qemu");
        println!("--- serial log ---");
        match std::fs::read_to_string(&slog) {
            Ok(s) => print!("{s}"),
            Err(e) => eprintln!("(could not read serial log: {e})"),
        }
        println!("qemu status={status:?} proof.ppm exists={} size={}", ppm.exists(), std::fs::metadata(&ppm).map(|m| m.len()).unwrap_or(0));
        return;
    }

    // The 'w' QEMU exe is a GUI-subsystem binary with no console, so
    // -serial stdio cannot work with it; log serial to a file instead
    // and print the log after QEMU exits.
    let consoleless = qemu.to_lowercase().ends_with("w.exe");
    let serial_log = PathBuf::from("winrus-serial.log");
    let mut cmd = Command::new(&qemu);
    if consoleless {
        let _ = std::fs::remove_file(&serial_log);
        cmd.arg("-serial")
            .arg(format!("file:{}", serial_log.display()));
    } else {
        cmd.arg("-serial").arg("stdio");
    }
    cmd
        .arg("-display").arg("none")
        .arg("-device")
        .arg("isa-debug-exit,iobase=0xf4,iosize=0x04")
        .arg("-drive")
        .arg(format!("format=raw,file={bios_path}"));

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "failed to start '{qemu}': {e}\n\
                 Install QEMU with: winget install -e --id SoftwareFreedomConservancy.QEMU"
            );
            exit(2);
        }
    };
    let status = child.wait().expect("failed to wait on qemu");
    if consoleless {
        println!("--- serial log ({}) ---", serial_log.display());
        match std::fs::read_to_string(&serial_log) {
            Ok(s) => print!("{s}"),
            Err(e) => eprintln!("(could not read serial log: {e})"),
        }
    }
    println!("--- QEMU exited ---");
    match status.code() {
        Some(QEMU_EXIT_SUCCESS) => {
            println!("RESULT: success (debug-exit 0x10 -> process 33). Kernel printed \"WinRus\" and exited cleanly.");
        }
        Some(QEMU_EXIT_FAILED) => {
            eprintln!("RESULT: kernel PANICKED (debug-exit 0x11 -> process 35). See serial output above.");
            exit(1);
        }
        Some(code) => {
            eprintln!("RESULT: unexpected QEMU exit code {code}.");
            exit(2);
        }
        None => {
            eprintln!("RESULT: QEMU terminated by signal.");
            exit(2);
        }
    }
}
