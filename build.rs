use std::path::PathBuf;

fn main() {
    // Set by cargo: build scripts should use this directory for output files.
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    // Set by cargo's artifact-dependency feature (see .cargo/config.toml).
    // Package and binary are both named "kernel" (kernel/Cargo.toml).
    let kernel = PathBuf::from(std::env::var_os("CARGO_BIN_FILE_KERNEL_kernel").unwrap());

    // Ask the firmware for a 1920x1080 framebuffer (the bootloader
    // falls back to the largest available smaller mode if unsupported).
    let mut boot_config = bootloader::BootConfig::default();
    boot_config.frame_buffer.minimum_framebuffer_width = Some(1920);
    boot_config.frame_buffer.minimum_framebuffer_height = Some(1080);

    // UEFI disk image.
    let uefi_path = out_dir.join("uefi.img");
    bootloader::UefiBoot::new(&kernel)
        .set_boot_config(&boot_config)
        .create_disk_image(&uefi_path)
        .unwrap();

    // BIOS disk image.
    let bios_path = out_dir.join("bios.img");
    bootloader::BiosBoot::new(&kernel)
        .set_boot_config(&boot_config)
        .create_disk_image(&bios_path)
        .unwrap();

    // Pass the disk image paths to src/main.rs as env variables.
    println!("cargo:rustc-env=UEFI_PATH={}", uefi_path.display());
    println!("cargo:rustc-env=BIOS_PATH={}", bios_path.display());
    println!("cargo:rerun-if-changed=kernel");
}
