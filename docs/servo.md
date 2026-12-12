# Servo

FerroSurf no usa las versiones de `servo` publicadas en crates.io: depende de Servo
**directamente desde git**, fijado a un commit concreto de la rama `main` de
[servo/servo](https://github.com/servo/servo). Así las correcciones del motor llegan sin
esperar a una versión de crates.io (por ejemplo, el placeholder de un `<input>` vacío con foco
ya no se pinta como seleccionado, fallo de Servo 0.8).

```toml
# crates/ferrosurf/Cargo.toml
servo = { git = "https://github.com/servo/servo", rev = "<sha de 40 caracteres>", default-features = false, features = [...] }
```

- Solo `servo` se nombra directamente; el resto de crates de Servo (`servo-script`,
  `servo-config`, stylo, …) vienen de ese mismo commit a través de `Cargo.lock`.
- `ferro://about` muestra el commit en uso (`build.rs` lo lee de `Cargo.toml`).
- Servo `main` declara `rust-version = 1.88` y su `rust-toolchain.toml` usa una versión
  concreta, pero ese archivo no se aplica a dependencias: FerroSurf compila con Rust estable.
- Dependencias de sistema: las mismas que antes (`.github/scripts/install-linux-deps.sh`,
  `install-windows-deps.ps1`). `mozjs_sys` descarga SpiderMonkey precompilado de las releases de
  servo/mozjs cuando existe para su versión y si no lo compila desde el código fuente.
- Audio y vídeo HTML5 (solo Linux): una segunda entrada `servo` en
  `[target.'cfg(target_os = "linux")'.dependencies]`, con el mismo `rev`, activa
  `media-gstreamer`. Necesita GStreamer ≥ 1.20 al compilar (`libgstreamer*-dev`) y al ejecutar
  (`gstreamer1.0-plugins-base/-good/-bad`, `gstreamer1.0-libav`). Sin ella Servo usa un backend
  vacío y ningún `<video>` se reproduce. `servo-bump.sh` mueve las dos líneas a la vez.
- La API de Servo para embebedores cambia con frecuencia: al subir de commit pueden hacer falta
  ajustes (delegados, eventos de entrada, `Opts`, `Preferences`).

## Subir de versión a mano

```bash
.github/scripts/servo-bump.sh            # último commit de servo/servo main
.github/scripts/servo-bump.sh <sha>      # o un commit concreto (40 caracteres)
cargo build -p ferrosurf && cargo clippy --all-targets -- -D warnings && cargo test --workspace
```

El script cambia el `rev` en `crates/ferrosurf/Cargo.toml` y ejecuta `cargo update -p servo`,
que solo vuelve a resolver los paquetes de Servo (y lo que su nuevo manifiesto exija, como otra
revisión de stylo); el resto de `Cargo.lock` no cambia.

## Actualización automática

`.github/workflows/servo-bump.yml` se ejecuta cada lunes (y a mano con *Run workflow*,
opcionalmente con un `rev`):

1. Parte de `development`, ejecuta `servo-bump.sh` y, si hay un commit nuevo, lo sube a la
   rama fija `chore/servo-bump` (forzando) y abre o actualiza un PR hacia `development`.
2. Los push y PR hechos con `GITHUB_TOKEN` **no disparan** otros workflows (`push` /
   `pull_request`), así que el CI no arrancaría solo. La excepción documentada es
   `workflow_dispatch`: el workflow lanza `ci.yml` por `workflow_dispatch` sobre
   `chore/servo-bump`. Esas ejecuciones quedan asociadas al commit del PR y aparecen como sus
   checks. Para repetirlas: *Actions → CI → Run workflow → rama `chore/servo-bump`*.
3. Si el CI sale en rojo, la API de Servo cambió: se arregla en esa misma rama antes de fusionar.

Permisos del workflow: `contents: write` (push de la rama), `pull-requests: write` (PR) y
`actions: write` (lanzar el CI). No necesita secretos.
