//! Compiles the Stage 13 example user programs (user/hello.rs,
//! user/echo.rs) for x86_64-unknown-none into OUT_DIR; the kernel
//! embeds them with include_bytes! and its ELF loader runs them.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let user_dir = manifest.join("..").join("user");
    let linker = user_dir.join("link.ld");
    for name in ["hello", "echo", "iotest", "apitest", "clock", "snake", "viewer", "sound"] {
        let src = user_dir.join(format!("{name}.rs"));
        let elf = out_dir.join(format!("{name}.elf"));
        let status = Command::new("rustc")
            .arg("--edition")
            .arg("2021")
            .arg("--target")
            .arg("x86_64-unknown-none")
            .arg("-C")
            .arg("panic=abort")
            .arg("-C")
            .arg("opt-level=2")
            .arg("-C")
            .arg("debuginfo=0")
            .arg(&src)
            .arg("-o")
            .arg(&elf)
            .arg("-C")
            .arg(format!("link-arg=-T{}", linker.display()))
            .status()
            .expect("failed to run rustc for user program (is x86_64-unknown-none installed?)");
        assert!(status.success(), "rustc failed for user/{name}.rs");
    }
    println!("cargo:rerun-if-changed=../user/hello.rs");
    println!("cargo:rerun-if-changed=../user/echo.rs");
    println!("cargo:rerun-if-changed=../user/iotest.rs");
    println!("cargo:rerun-if-changed=../user/apitest.rs");
    println!("cargo:rerun-if-changed=../user/clock.rs");
    println!("cargo:rerun-if-changed=../user/snake.rs");
    println!("cargo:rerun-if-changed=../user/viewer.rs");
    println!("cargo:rerun-if-changed=../user/sound.rs");
    println!("cargo:rerun-if-changed=../user/sdk.rs");
    println!("cargo:rerun-if-changed=../user/link.ld");
    println!("cargo:rerun-if-changed=build.rs");
}
