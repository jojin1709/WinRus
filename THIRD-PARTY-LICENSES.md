# Third-party licenses

WinRus itself is licensed under the PolyForm Strict License 1.0.0
(see `LICENSE`). The third-party crates below keep their own licenses;
this file records them for attribution. Version numbers refer to
`Cargo.lock` in this repository, which pins the full dependency tree.

## Direct dependencies

| Crate | Version | License | Role in WinRus |
| --- | --- | --- | --- |
| `bootloader` | 0.11.17 | MIT OR Apache-2.0 | Host-side bootable disk-image creation (build only) |
| `bootloader_api` | 0.11.17 | MIT OR Apache-2.0 | Kernel entry point, `BootInfo`, bootloader config |
| `x86_64` | 0.15.5 | MIT/Apache-2.0 | IDT/GDT/TSS, paging types, port I/O, segment registers |
| `fontdue` | 0.9.5 | MIT OR Apache-2.0 OR Zlib | TrueType rasterizer for smooth UI and console text (scalar path, `hashbrown` feature) |
| `linked_list_allocator` | 0.10.6 | Apache-2.0/MIT | Kernel heap (`LockedHeap` global allocator) |

Notes on individual crates and fonts:

- Fonts (in `kernel/assets/fonts/`, embedded in the kernel image):
  Noto Sans Regular (SIL Open Font License 1.1, see `NOTO-OFL.txt`)
  for UI text, and JetBrains Mono Regular (SIL Open Font License 1.1,
  see `JETBRAINS-OFL.txt`) for console grids. Both are rasterized at
  runtime by `fontdue`.
- `fontdue` transitive dependencies: `ttf-parser` (MIT OR Apache-2.0),
  `hashbrown` (MIT OR Apache-2.0), `foldhash` (Zlib), `core_maths`
  (MIT), `libm` (MIT), `allocator-api2` (MIT OR Apache-2.0) and
  `equivalent` (Apache-2.0 OR MIT).
- `bootloader` / `bootloader_api`: from the rust-osdev bootloader
  project. The bootloader binaries it builds at image-creation time are
  part of that project and remain under its MIT OR Apache-2.0 license.

## Transitive dependencies

Transitive crates pulled in by the above (including host-only build
dependencies of the `bootloader` crate, which are not linked into the
kernel image) are pinned in `Cargo.lock`. In the current lockfile they
are licensed as follows, per each package's own `Cargo.toml`:

- MIT OR Apache-2.0 (dual): `bit_field`, `bitflags`, `cfg-if`,
  `const_fn`, `crc`, `crc-catalog`, `errno`, `futures-core`,
  `futures-task`, `futures-util`, `getrandom`, `itoa`, `libc`,
  `lock_api`, `log`, `mbrman`, `once_cell`, `proc-macro2`, `quote`,
  `rustversion`, `scopeguard`, `serde`, `serde_core`, `serde_derive`,
  `serde_json`, `serde-big-array`, `syn`, `tempfile`, `thiserror`,
  `thiserror-impl`, `uuid`, `volatile`, `wasm-bindgen` (and related),
  `windows-link`, `windows-sys`, `anyhow`, `bincode` is MIT (see below).
- MIT only: `bincode`, `bitvec`, `fatfs`, `funty`, `gpt`, `radium`,
  `slab`, `tap`, `wyz`, `zmij`.
- Unlicense OR MIT: `byteorder`, `memchr`.
- Apache-2.0 OR MIT: `fastrand`, `pin-project-lite`.
- Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT (host-only,
  via `tempfile`/`getrandom`): `linux-raw-sys`, `rustix`.
- (MIT OR Apache-2.0) AND Unicode-3.0: `unicode-ident`
  (host/compiler helper only).
- MIT OR Apache-2.0 OR LGPL-2.1-or-later (host-only): `r-efi`.

Each package is distributed with its full license text in its crate
package (see https://crates.io/crates/<name>). This summary does not
replace those license texts; in case of any discrepancy the original
package licenses govern those components.
