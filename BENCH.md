# Benchmark suite

`revisa bench` (dev-tools only) runs the domain-layer pipeline stage by stage over a deterministic generated corpus and reports median wall time plus machine-independent counters. GUI/frame-path costs are out of scope.

```
mise run bench                            # scale 1, 3 iterations, table output
mise run bench -- --scale 5 --json        # bigger corpus, JSON output
mise run bench -- --filter walk           # only stages matching a substring
mise run bench -- --left DIR --right DIR  # external corpus (no rename scoring)
```

## Stages

| Stage | Measures |
|---|---|
| `walk` | Directory scan + pairing + rename detection. `candidates` = deleted × added before detection; `precision`/`recall` score detected renames against the generated ground truth. |
| `read-diff` | Read contents + Histogram line diff, sequential (per-file phase-1 cost). |
| `highlight-init` | Syntax dump + theme load. |
| `highlight` | Raw syntect throughput, every side parsed independently, broken out per extension. |
| `highlight-pair` | The app's highlight path: both sides of a pair, parsing once the lines they share while their parse states agree. Compare against `highlight` for what sharing buys. `parsed_lines` = lines syntect was fed (measured; lines too long to highlight are not fed); `prefix_only_lines` = what it would be fed sharing only the common leading run; `floor_lines` = what it would be fed if the states re-converged the moment the text does; `equal_runs` = points where the sides can re-join. The two bounds count every line: `parsed_lines` falls below `floor_lines` by the lines too long to feed, and exceeds `prefix_only_lines` on pairs that share nothing (a rename that changes syntax, a diff whose line numbering disagrees with the content). Broken out per edit shape. |
| `compose` | Full `FileDiffData` construction: diff + highlight + inline diff + styled spans (the cost of opening one file). `styled_mb` = resident span memory. |
| `search-snapshot` | The per-dispatch `SearchableFileData` corpus snapshot. |
| `search[q]` | Searching all files per query and grouping the results, as the background worker does. `result_mb` = resident match memory. |
| `fold` | `FoldState` construction + unified prefix-sum, ×8 reps. |
| `fuzzy[q]` | Quick-picker matching over all paths, ×64 reps. |

The corpus (seeded, reproducible) mixes languages (rs/go/md/yaml/json), sizes (40–1200 lines), and change kinds: modifications, exact renames, near renames (10/30% edits), adds/deletes (some with identical line counts, adversarial for size-based rename pre-filters), a binary pair, and an oversized file (above the generated corpus's own `max_diff_lines` of 4,000; external corpora use the app default). Modifications cycle through edit shapes: `clustered` (1–3 regions), `scattered` (uniform), `appended` (blocks at the end), `header` (top 10% only), and `divergent` (one inserted line that opens a construct the grammar keeps open to EOF, so the parse states never re-converge despite a long equal suffix). Counts multiply with `--scale`; wall times are machine-dependent, counters are not.

## Startup timeline

The bench stages time work in isolation. Ordering questions — which thread the window waits for, when each file's diff reaches the UI — need a real launch:

```
cargo run --release --features dev-tools -- diff --timeline --left DIR --right DIR
```

With `--timeline` (dev-tools only) the app prints to stderr, with milliseconds since `main` started:

| Line | When |
|---|---|
| `T <ms> walk_done` | Directory scan and pairing finished; the fonts and preload threads start. |
| `T <ms> fonts_done` | Fonts thread finished. |
| `T <ms> phase1_done` | Preload thread: every file read and diffed (diff stats complete); file 0's build starts. The gap from `walk_done` also holds the syntax and theme load, which comes first. |
| `T <ms> preload_done` | Preload thread finished. |
| `T <ms> creator` | The window exists (eframe calls the app creator). |
| `T <ms> fonts_joined`, `preload_joined` | The window thread has each thread's result. A join right after the thread's `_done` means the window waited for it. |
| `T <ms> order <file>…` | File indices in sidebar order. |
| `T <ms> frame1` | First frame. |
| `T <ms> content1` | First frame past the scale-factor warm-up, i.e. with content. |
| `T <ms> L <file>` | That file's background diff was drained by the UI, which is not when it was computed: results ready during the warm-up all show at `content1`, and later ones wait for the next frame, up to the 100 ms repaint coalescing. |
| `T <ms> all_loaded` | First frame with every file loaded. |

The flag only observes: the app keeps its normal repaint cadence and stays open, so a script has to close it (kill it on `all_loaded`). Times are wall clock and vary run to run; take several launches. The windowless `storm` probe drives the same `AppState` but has no window, fonts or creator, so it cannot stand in for this.
