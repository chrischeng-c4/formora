# Cooking and Packaging

Cook a `.formora` project into a deterministic, self-contained folder, bundle it with a runtime executable, verify every SHA-256 digest, and run it headlessly without the original project.

## Core Operations

- `cook.build`: prune unreachable assets, verify SHA-256 digests, strip authoring links, write canonical JSON
- `package.build`: cook, copy the target runner executable, and write `manifest.json`
- `package.verify`: verify `manifest.json`, `runtime_version`, and every file's size and SHA-256 digest
- `package.run`: verify the package and run fixed simulation ticks with optional headless PNG captures

Supported targets: `windows-x86_64`, `linux-x86_64`, `macos-aarch64`, `macos-x86_64`.

## Example: Cook, Package, Verify, and Run

```bash
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) TARGET=macos-aarch64 ;;
  Darwin-x86_64) TARGET=macos-x86_64 ;;
  Linux-x86_64) TARGET=linux-x86_64 ;;
  MINGW*-x86_64|MSYS*-x86_64|CYGWIN*-x86_64) TARGET=windows-x86_64 ;;
  *) TARGET=linux-x86_64 ;;
esac
formora project init --project demo.formora
formora batch --project demo.formora --input '{"operations":[{"operation":"scene.create","input":{"id":"floor","kind":"plane","size":[6,6]}},{"operation":"scene.create","input":{"id":"box","kind":"cube","size":[1,1,1],"translation":[0,0,0.5]}},{"operation":"scene.create","input":{"id":"sun","kind":"light","intensity":2.0,"translation":[2,-2,4]}},{"operation":"scene.create","input":{"id":"cam","kind":"camera","translation":[3,-3,2.5],"rotation_euler_degrees":[65,0,45]}},{"operation":"scene.set_active_camera","input":{"id":"cam"}}]}'
formora render image --project demo.formora --view iso --width 256 --height 256 --engine cpu --output preview.png
formora cook build --project demo.formora --target "$TARGET" --output cooked
formora package build --project demo.formora --target "$TARGET" --output pkg
formora package verify --dir pkg
formora package run --dir pkg --ticks 60 --seed 1 --render-every 60 --output shots
```

## Notes

- When `--target` matches the host target, `package.build` uses the current `formora` executable automatically; cross-target builds require `--runner`.
- `package.verify` exits with `2` when files are missing, tampered, or built for another runtime version.
- See [packaging.md](../packaging.md) for manifest format and error codes.
