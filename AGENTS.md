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
- GitHub Pages is built and deployed by GitHub Actions from
  **master** (`.github/workflows/pages.yml`; Pages source =
  GitHub Actions). After pushing master, verify the workflow run
  and the live site (check `gh api repos/jojin1709/WinRus/pages`
  + curl).
- See also the `winrus-release-and-git` skill in
  `.opencode/skills/winrus-release-and-git/SKILL.md`.

## Website rules

- Site lives in `website/` (Astro + Starlight), deployed by the
  GitHub Actions workflow in `.github/workflows/pages.yml`;
  Pages source is **GitHub Actions** (not a branch).
- Never mention other websites by name in commits or on the site.
- Roadmap/stats pages are generated at build time from
  `ROADMAP.md` + `test-results.json` (`website/scripts/gen.mjs`) —
  keep `test-results.json` current after each suite run.
- Screenshots must come from the current build at native size
  (harness proof dumps), optimized PNGs with alt text.
- Verify before pushing: `npm run build`, `npm run check-links`,
  and visual checks at 375/768/1440 (headless Chrome/Edge
  screenshots; note headless window-size clamps layout to 500px —
  use CDP device emulation for true 375px captures).
- Design tokens for the kernel UI live in `DESIGN.md`; website
  colours/type follow the same tokens (see
  `website/src/styles/custom.css`).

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
