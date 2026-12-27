# Animation

Formora supports skeletal rigs, automatic skin weights, IK/transform constraints, keyframed animation actions, expression drivers, and relative shape keys.

## Core Operations

- **Rigs**: `rig.create`, `rig.bone_set`, `rig.bone_remove`, `rig.bind`, `rig.weights_auto`, `rig.weights_edit`, `rig.pose_set`, `rig.match_pose`, `rig.template`, `rig.query`, `rig.validate`
- **Actions & drivers**: `anim.action_create`, `anim.key_set`, `anim.key_remove`, `anim.driver_set`, `anim.driver_remove`, `anim.query`, `anim.sample`
- **Shape keys**: `shapekey.create`, `shapekey.set`, `shapekey.query`, `shapekey.remove`
- **Constraints**: `constraint.add`, `constraint.set`, `constraint.query`, `constraint.remove`

## Example: Biped Rig, Keyframe Action, Shape Key, and IK Constraint

```bash
formora project init --project anim.formora
formora ops run rig.template --project anim.formora --input '{"height":1.8,"kind":"biped","mesh":"body","rig":"hero"}'
formora ops run rig.validate --project anim.formora --input '{"rig":"hero"}'
formora ops run scene.create --project anim.formora --input '{"id":"foot_target","kind":"empty","translation":[0.15,0.0,0.0]}'
formora ops run constraint.add --project anim.formora --input '{"bone":"shin.L","chain_length":2,"id":"ik_leg_l","influence":1.0,"rig":"hero","target":"foot_target","type":"ik"}'
formora ops run constraint.query --project anim.formora --input '{"rig":"hero"}'
formora ops run shapekey.create --project anim.formora --input '{"key":"blink","mesh":"body","offsets":[{"delta":[0.0,0.0,0.01],"vertex":0}]}'
formora ops run shapekey.query --project anim.formora --input '{"mesh":"body"}'
formora ops run anim.action_create --project anim.formora --input '{"action":"idle","end":1.0,"fps":30.0,"loop":true,"start":0.0}'
formora ops run anim.key_set --project anim.formora --input '{"action":"idle","keys":[{"interpolation":"linear","time":0.0,"value":0.0},{"time":1.0,"value":0.5}],"target":"/entities/foot_target/translation/2"}'
formora ops run anim.sample --project anim.formora --input '{"action":"idle","time":0.5}'
```

## Notes

- All times are in seconds and angles in files are in radians.
- Always run `rig.validate` after modifying bones or skin weights to catch unbound vertices or stale bindings.
- See [modeling.md](modeling.md) for mesh creation and [games.md](games.md) for runtime playback.
