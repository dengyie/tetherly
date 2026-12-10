# Tetherly Documentation Baseline Implementation Plan

> **For agentic workers:** This plan is executed inline in the current isolated worktree. It establishes the current documentation baseline before any business-code repair.

**Goal:** Make the repository and Obsidian documentation describe one current Tetherly baseline, preserve historical evidence without presenting it as live guidance, and leave a focused repair queue aligned with the project goal.

**Architecture:** `docs/STATUS.md` is the single current-facts page. `docs/DEVELOPMENT.md` remains the implementation and architecture handbook, while ADRs remain decision records, release notes remain immutable release evidence, and legacy/review documents are explicitly historical. Obsidian keeps one canonical project index that routes to the repository status page and does not duplicate the full historical log.

**Tech Stack:** Markdown, Git, repository-local shell/Python checks, Obsidian vault governance scripts.

## Global Constraints

- Current code baseline is workspace `v0.6.4` at commit `99713634a60ea78da21e2088f988d7867ef9a044`.
- Repository edits stay in the isolated `codex/docs-status-baseline` worktree; the protected `main` worktree remains untouched.
- Obsidian edits are made directly on the vault `master` branch.
- This phase changes documentation only; business-code fixes are recorded as a prioritized queue with evidence and acceptance criteria.
- Historical review, release, and migration evidence is retained and labeled rather than silently deleted.

### Task 1: Establish the repository documentation map and current status

**Files:**
- Create: `docs/STATUS.md`
- Create: `docs/INDEX.md`
- Create: `docs/superpowers/plans/2026-12-10-documentation-baseline.md`

- [x] Record the current version, commit, API surface, ports, validation baseline, documentation authority order, known limitations, and prioritized repair queue in `docs/STATUS.md`.
- [x] Record the purpose and lifecycle of every top-level documentation family in `docs/INDEX.md`.
- [x] Link both pages from the main development handbook and README documentation entry points.

### Task 2: Add historical boundaries to existing long-form documents

**Files:**
- Modify: `docs/DEVELOPMENT.md`
- Modify: `docs/CONTROL_CLIENT_DEVELOPMENT.md`
- Modify: `docs/LEGACY_API_MAP.md`
- Modify: `docs/REVIEW_REMEDIATION_PLAN.md`

- [x] Replace stale “current” claims with a banner pointing to `docs/STATUS.md`.
- [x] Preserve historical sections, but mark old versions, freezes, and release gates as historical records.
- [x] Correct the control-client polling statement to distinguish SSE-driven resource state from deliberate remote-desktop runtime polling.
- [x] State that the legacy API map is migration history and that the old routes are deleted.
- [x] Archive the old remediation plan in place and list only the current review queue in `docs/STATUS.md`.

### Task 3: Synchronize the canonical Obsidian project entry

**Files:**
- Modify: `/Users/mango/Library/Mobile Documents/iCloud~md~obsidian/Documents/obsidian-note/Note/Project/tetherly/tetherly 开发文档.md`
- Modify: `/Users/mango/Library/Mobile Documents/iCloud~md~obsidian/Documents/obsidian-note/00.MOC/routers/projects.md`
- Modify: `/Users/mango/Library/Mobile Documents/iCloud~md~obsidian/Documents/obsidian-note/00.MOC/项目索引.md`

- [x] Update the quick-read baseline to `v0.6.4` and the current commit.
- [x] Route readers to repository `docs/STATUS.md`, `docs/INDEX.md`, and `docs/releases/v0.6.4.md` as the current source set.
- [x] Remove stale `v0.5.0`/`v0.2.9` claims from the project route while retaining the long note as historical context.
- [x] Run vault governance checks and confirm the vault remains on `master`.

### Task 4: Verify the documentation contract

- [x] Run `git diff --check` and inspect the complete diff.
- [x] Check repository Markdown links and current version references with deterministic scripts.
- [x] Run Obsidian `doc-check --quick` (or the narrow governance checks when a full check is unavailable).
- [x] Confirm repository status contains documentation changes only and report the previously verified code-test baseline separately.
