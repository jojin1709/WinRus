use std::path::PathBuf;

fn main() {
    // Set by cargo: build scripts should use this directory for output files.
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    // Set by cargo's artifact-dependency feature (see .cargo/config.toml).
    // Package and binary are both named "kernel" (kernel/Cargo.toml).
    let kernel = PathBuf::from(std::env::var_os("CARGO_BIN_FILE_KERNEL_kernel").unwrap());

    // UEFI: the bootloader crate picks the LAST GOP mode that is at
    // least the requested minimum, so any satisfiable minimum ends up
    // selecting the largest mode (2560x1600 in QEMU/OVMF here) - a
    // window far bigger than a laptop screen. Requesting an impossible
    // minimum makes it skip set_mode entirely, keeping the firmware
    // default mode (measured: 1280x800), which fits typical displays.
    // The kernel additionally caps its logical size (see display.rs).
    let mut uefi_config = bootloader::BootConfig::default();
    uefi_config.frame_buffer.minimum_framebuffer_width = Some(9999);
    uefi_config.frame_buffer.minimum_framebuffer_height = Some(9999);

    // BIOS/VBE: proven 1280x720 minimum. (Quality-pass experiment:
    // requesting 1600x900 here still yields 1280x720 — the BIOS VBE
    // path ignores larger requests. 1600x900 is available on the
    // UEFI path via the VGA xres/yres EDID device in the runner.)
    let mut bios_config = bootloader::BootConfig::default();
    bios_config.frame_buffer.minimum_framebuffer_width = Some(1280);
    bios_config.frame_buffer.minimum_framebuffer_height = Some(720);

    // UEFI disk image.
    let uefi_path = out_dir.join("uefi.img");
    bootloader::UefiBoot::new(&kernel)
        .set_boot_config(&uefi_config)
        .create_disk_image(&uefi_path)
        .unwrap();

    // BIOS disk image.
    let bios_path = out_dir.join("bios.img");
    bootloader::BiosBoot::new(&kernel)
        .set_boot_config(&bios_config)
        .create_disk_image(&bios_path)
        .unwrap();

    // Pass the disk image paths to src/main.rs as env variables.
    println!("cargo:rustc-env=UEFI_PATH={}", uefi_path.display());
    println!("cargo:rustc-env=BIOS_PATH={}", bios_path.display());
    println!("cargo:rerun-if-changed=kernel");
}
