# Installed agent skills — sources and licences

Skills live in `.opencode/skills/<name>/` (folder name matches the
`name:` field in each SKILL.md). They only guide design work; no
skill code runs as part of WinRus itself. The website build does
not depend on them at runtime.

| Skill | Source | Commit (shallow-clone HEAD at install) | Licence |
|---|---|---|---|
| `frontend-design` | https://github.com/anthropics/skills (`skills/frontend-design/`) | `c82f95b` | **Apache-2.0** (full text in the skill folder's `LICENSE.txt`) |
| `ui-ux-pro-max` | https://github.com/nextlevelbuilder/ui-ux-pro-max-skill (`.claude/skills/ui-ux-pro-max/`) | `24355cf` | **MIT** (repo-root `LICENSE`, © 2024 Next Level Builder; copy included in the skill folder) |
| `winrus-release-and-git` | Project-local (authored for WinRus) | in-repo | Project licence (PolyForm Strict 1.0.0, see `LICENSE`) |

Install notes:

- Cloned shallow into a temp folder outside this repo, then copied
  only the single skill folder. No `curl | sh`, no global installers.
- `ui-ux-pro-max` audit before installing: main Python scripts use
  only the standard library (`csv`, `json`, `re`, `os`, `sys`,
  `tempfile`, `pathlib`, `urllib.parse` for URL *parsing* only);
  no network fetching, no `subprocess`/`eval`/`exec` in the main
  scripts (subprocess appears only in its own tests, invoking the
  local CLI); writes are temp preview files or explicit
  project-output persistence; no obfuscated code observed.
  Verdict: safe to install as guidance/data.
- Reinstall/refresh: re-clone upstream at the recorded URL, copy the
  skill folder again, update the commit hash above.
