# Profiling and Budgets

Measure deterministic scene cost and runtime timings headlessly, enforce named budgets with top-10 contributor attribution, and catch regressions between saved profile reports.

## Core Operations

- `profile.run`: measure deterministic metrics, fixed-tick/frame timings, and optional Chrome trace JSON
- `budget.set`: store or replace a named budget in `project.json`
- `budget.check`: check a named budget (exits `0` when passed, `2` when exceeded)
- `profile.compare`: compare two saved profile reports (exits `2` on metric regressions)

## Example: Profile, Set Budget, Check, and Compare

```bash
formora project init --project perf.formora
formora ops run scene.create --project perf.formora --input '{"id":"box","kind":"cube","size":[1,1,1]}'
formora ops run profile.run --project perf.formora --input '{"frames":0,"output":"before.json","ticks":10,"trace":"trace.json"}'
formora ops run budget.set --project perf.formora --input '{"draw_calls":100,"name":"desktop","triangles":2000000}'
formora ops run budget.check --project perf.formora --input '{"name":"desktop"}'
formora ops run scene.create --project perf.formora --input '{"id":"box2","kind":"cube","size":[1,1,1],"translation":[2,0,0]}'
formora ops run profile.run --project perf.formora --input '{"frames":0,"output":"after.json","ticks":10}'
formora ops run profile.compare --input '{"left":"before.json","max_regression_percent":20.0,"right":"after.json"}' # exit: 2
```

## Notes

- Deterministic metrics (`triangles`, `vertices`, `draw_calls`, `instances`, `lights`, `texture_bytes`, `mesh_bytes`, `entities`, `cooked_bytes`) do not require a GPU adapter.
- Without a GPU adapter, `profile.run` emits warning `render.no_adapter` and leaves `frame_ms` fields `null`.
- See [profiling.md](../profiling.md) for metric definitions and limits.
