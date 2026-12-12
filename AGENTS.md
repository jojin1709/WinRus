# WinRus — agent/project rules

WinRus is a hobby x86_64 OS written from scratch in Rust (no C/C++,
no Microsoft code/assets; original artwork only). Tested only in
QEMU — never write to real disks/USB.

## Git rule (updated by project owner)

- **master is the main branch on GitHub.** All completed work lives
  there. **No pull requests, ever. No merging PRs.**
- One branch per stage (`stage<N>-<name>`), stacked from the
  previous stage's branch.
- Workflow per stage: implement on the stage branch → build → run
  the full test suite (all `testN` modes) → fix failures →
  **merge the stage branch into master locally** → build + full
  test suite again on master → `git push origin master` directly
  (gh-authenticated). Keep the stage branch as a backup; do not
  delete it.
- **Never force-push to master and never rewrite published history**
  without asking the owner first. Fix conflicts/rejections properly
  and report them.
- GitHub Pages serves from **master /docs** (source branch = master).
  After pushing master, verify the live site serves the latest
  version (check `gh api repos/jojin1709/WinRus/pages` + curl).
- See also the `winrus-release-and-git` skill in
  `.opencode/skills/winrus-release-and-git/SKILL.md`.

## Engineering rules

- Rust only for OS code; inline asm only where the CPU requires it.
- Tell the owner before adding any crate/font, with its licence.
  Never fake a feature or ship a dead button; if something is
  partly impossible, finish what works and mark the rest not-done
  in ROADMAP.md and README.md.
- Keep every old test passing; add a test mode per stage
  (`cargo run -- test<N>` in src/main.rs).
- QEMU only for testing. Default: BIOS boot + WHPX + SDL native
  window (DPI manifest auto-installed by the runner).
  `QEMU_BOOT=uefi` (1600x900 EDID) and `QEMU_ACCEL=tcg` override.
- After test runs that wipe the disk, restore the owner's disk:
  `tools\disk-backup-pre-stage7.img` → `winrus-disk.img`.
- Update README.md (features/limitations) and ROADMAP.md
  (checkboxes + status) with every stage; refresh website
  screenshots in docs/ when the UI changes.
- Kill stale QEMU processes before builds/tests (image locks).
