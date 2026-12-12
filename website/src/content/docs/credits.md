---
title: Credits
description: Crates, fonts, artwork and design skills used by WinRus, with their licences.
---

## Rust crates (direct)

| Crate | Version | Licence | Role |
|---|---|---|---|
| `bootloader` | 0.11.17 | MIT OR Apache-2.0 | Bootable disk-image creation (build-time) |
| `bootloader_api` | 0.11.17 | MIT OR Apache-2.0 | Kernel entry point and BootInfo |
| `x86_64` | 0.15.5 | MIT/Apache-2.0 | IDT/GDT/TSS, paging, port I/O |
| `fontdue` | 0.9.5 | MIT OR Apache-2.0 OR Zlib | TrueType rasterizer (scalar path) |
| `linked_list_allocator` | 0.10.6 | Apache-2.0/MIT | Kernel heap allocator |

Transitive dependencies (ttf-parser, hashbrown, foldhash,
core_maths, libm, and build-time crates) keep their own licences;
the full pinned list with licences is in the repository's
`THIRD-PARTY-LICENSES.md`.

## Fonts

- **Noto Sans** (UI text) and **JetBrains Mono** (console grids) —
  SIL Open Font License 1.1, embedded in the kernel image with
  their licence texts alongside.

## Artwork

- Four-diamond logo and the night-lake desktop wallpaper:
  original artwork supplied by the project owner for WinRus.
- All in-OS icons and window chrome are drawn with the kernel's
  own graphics primitives (no external image assets).

## Design skills (agent tooling)

Installed under `.opencode/skills/` to guide this site's design;
they are not part of the OS or the site build:

- `frontend-design` — Apache-2.0
- `ui-ux-pro-max` — MIT (includes data catalogues; audited before
  install — see `SKILLS-SOURCES.md` in the repository)

## QEMU

WinRus is developed and tested in QEMU (GPLv2). QEMU is not
redistributed with WinRus.
