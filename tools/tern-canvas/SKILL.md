---
name: tern-canvas
description: Native Tern `.terncanvas` compiler for architecture, specification, and change maps (карты, диаграммы, схемы). Load explicitly via `presenting`, `tern-workspace`, or `/tern-canvas`.
disable-model-invocation: true
---

# Tern canvas

HARD GATE: default deliverable is a native `.terncanvas` compiled from canonical `tern.canvas.ir@1`, never a text flow, HTML diagram, or Codechart flow. Never treat a successful JSON compile as proof of native rendering, silently fall back to a flow, or use the owner's live desktop as a test stand.

## Paths

- Compiler: `/home/q/dev/qol/workflow/tern/tools/tern-canvas/scripts/build_canvas.py`
- Tests: `/home/q/dev/qol/workflow/tern/tools/tern-canvas/scripts/test_build_canvas.py`
- Style config: `/home/q/.config/tern/tern-omp-canvas.json` (`locale: "ru"`, palette, typography, `profiles.<view>`)
- Research facts: `/home/q/dev/qol/workflow/tern/tools/tern-canvas/researches/README.md`

## Progressive disclosure (read ONLY when compiling)

Explicit opt-out/format wins. Skip for routine fixes, isolated questions, or interim status. Choose one view and read ONLY its matching reference alongside this file before authoring IR:

- `architecture` (`references/architecture.md`) — existing project, ownership, dependencies.
- `specification` (`references/specification.md`) — feature/ТЗ design, states, transitions (update the same board on meaningful changes).
- `changes` (`references/changes.md`) — requested change map or finalization with significant contract/dependency impact (`--spec` optional).

## Compile & verify contract

1. **Author canonical IR (`tern.canvas.ir@1`)**: inspect real sources and record exact paths, ranges, revisions, and unknowns. Set `canvas.project`, `canvas.view`, `canvas.id`, `provenance.revision`, stable flat `nodes`, valid `edges`, and optional absolute `sourceRoot` + relative `anchor: {path, line}`. Never embed secrets. Use `code` nodes (`sourcePath` + line range) for key evidence (real lexer / semantic Markdown renderer). Keep semantic facts separate from layout/style.
2. **Russian display fields (default locale `ru`)**: set `canvas.title_ru`, `canvas.subtitle_ru`, node `label_ru`, `kind_ru`, `group_ru`, `status_ru`, `summary_ru`, edge `label_ru`, and `provenance.summary_ru` for every user-facing value. Leave base fields, IDs, source paths, code, Markdown bodies, language tags, API/product names, acronyms, and filenames untranslated.
3. **Output folder & compile**: store one board per folder under `~/storage/projects/tern-canvas/<project>/<board>/` with `ir.json`:
   ```bash
   python3 /home/q/dev/qol/workflow/tern/tools/tern-canvas/scripts/build_canvas.py \
     --ir ir.json --output <view>.terncanvas --manifest manifest.json
   ```
   Reuse the same folder/IDs on updates so moved cards and manual notes persist; never overwrite mismatched projects or unrelated files under `~/storage/projects`.
4. **Open & verify native surface**: open via Tern native picker (`ctrl+a>t` or `plugin.tern-omp-tools.open-canvas-picker`), never legacy Codechart flow. Verify title/subtitle/groups, point-routed arrows clearing node and code-card bounds, line-numbered code cards, and zero overlaps/clipping; if native runtime is unavailable, report the exact gap as unverified. Iterate on IR/layout/config, never hand-edit rendered `.terncanvas` JSON.

## Pre-yield self-check

- `.terncanvas`, `manifest.json`, and code-card PNGs exist under `~/storage/projects/tern-canvas/<project>/<board>/`.
- IR edges validate, Russian display fields cover all user-facing copy, and no path escapes or blank/clipped cards remain.
- Native opening was verified or explicitly marked unverified, and no text-flow artifact was presented as the result.
