# Games

Formora runs games at a deterministic fixed tick rate (`1..=240` Hz, default `60`). Scenes can attach game components, triggers, state machines, input maps, and sandboxed WASM/WAT scripts.

## Core Operations

- **Authoring**: `game.template`, `game.set_component`, `game.set_camera`, `game.set_trigger`, `state_machine.set`, `input.set_map`
- **Scripts**: `script.add`, `script.check`
- **Simulation & replay**: `play.run`, `play.state`, `play.events`, `play.replay`, `play.query_sight`

## Example: Game Template, Input Map, and Deterministic Simulation

```bash
formora project init --project game.formora
formora ops run game.template --project game.formora --input '{"name":"robot_course"}'
formora ops run input.set_map --project game.formora --input '{"actions":{"jump":{"keyboard":["Space"]}},"axes":{"move_forward":{"gamepad":["LeftStickY"],"keyboard":["KeyW","KeyS"]}}}'
formora ops run play.run --project game.formora --input '{"seed":7,"ticks":60}'
formora ops run play.state --project game.formora --input '{"tick":60}'
formora ops run play.events --project game.formora --input '{"ticks":60}'
```

## Notes

- `play.run` does not modify the project and reports `final_state_sha256` for deterministic comparison with `package.run`.
- Use `script.check` to validate WASM/WAT syntax, imports, exports, and size limits before running simulation ticks.
- See [packaging.md](packaging.md) to ship a self-contained runnable package and [performance.md](performance.md) to measure tick timings.
