---
name: winrus-release-and-git
description: WinRus release and git workflow — master is the main branch, direct pushes only (no PRs), per-stage merge-to-master cycle, GitHub Pages from master/docs, and release verification steps.
---

# WinRus release and git workflow

## Branch model

- `master` is the main branch on GitHub and always carries the
  latest completed work. **No pull requests. No PR merges.**
- One branch per stage (`stage<N>-<name>`), created from the
  previous stage's branch. Stage branches are kept as backups
  after merging; never delete them without being asked.
- **Never force-push to master. Never rewrite published history**
  without asking the project owner first.

## Per-stage cycle

1. Branch from the previous stage branch.
2. Implement the stage; add/extend a harness test mode
   (`cargo run -- test<N>`).
3. Build + run the **full** suite on the stage branch
   (test2, test5, test6, test7, test8, test9, test10, test11,
   test12, test13, … plus quick testexc/testfix/testwrap).
   Disk-wiping tests (test6/test10/test11/test12) need a fresh
   `winrus-disk.img` deleted first; restore the owner's backup
   (`tools\disk-backup-pre-stage7.img`) afterwards.
4. Update ROADMAP.md (checkboxes + status + proof) and README.md.
5. Commit the stage on its branch and push it directly
   (`git push -u origin <branch>`) as a backup.
6. `git checkout master`, merge the stage branch locally
   (fast-forward when possible, otherwise a normal merge commit;
   resolve conflicts properly and report them).
7. Build + full test suite again on master.
8. `git push origin master` directly (gh-authenticated).
   On rejection: pull/rebase carefully, never force; tell the
   owner if blocked.
9. Refresh website screenshots under `docs/` when the UI changed
   (land them via the same cycle so master carries them), then
   verify Pages (below).

## GitHub Pages

- Source: branch **master**, path **/docs**
  (`gh api repos/jojin1709/WinRus/pages` shows `source.branch`).
- Repo must be **public** for Pages on a free plan.
- After pushing master: poll the pages API until
  `status == built`, then curl https://jojin1709.github.io/WinRus/
  and confirm HTTP 200 + current title/content. If the source
  branch is wrong, PUT it back to master:
  `gh api repos/jojin1709/WinRus/pages --method PUT --input <json>`
  with `{"source":{"branch":"master","path":"/docs"}}`.

## Reporting

After each stage: short summary to the owner (what works, test
results, honest gaps), then continue to the next stage without
waiting unless blocked, a test keeps failing after several honest
attempts, or a new crate's licence is non-permissive (ask first
about *any* new crate/font, with its licence).
