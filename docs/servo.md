# Servo

FerroSurf no usa las versiones de `servo` publicadas en crates.io: depende de Servo
**directamente desde git**, a través de nuestro fork
[FerroApps/FerroServo](https://github.com/FerroApps/FerroServo), fijado a un commit concreto de su
rama `ferrosurf`. Esa rama es el `main` de [servo/servo](https://github.com/servo/servo) más
nuestros parches encima. Así las correcciones del motor llegan sin esperar a una versión de
crates.io, y podemos arreglar en el motor lo que haga falta.

```toml
# crates/ferrosurf/Cargo.toml
servo = { git = "https://github.com/FerroApps/FerroServo", rev = "<sha de 40 caracteres>", default-features = false, features = [...] }
```

## El fork FerroServo

- `main` refleja servo/servo y no se toca. Nuestro trabajo va en ramas `feat/*` o `fix/*` con PR
  hacia `ferrosurf`. Nunca se abren PR a servo/servo.
- Parches actuales: Media Source Extensions (`MediaSource`, `SourceBuffer`; crate
  `components/media/mse` y elemento GStreamer `servomsesrc`), detrás de la preferencia
  `dom_media_source_enabled`, que FerroSurf activa con las funciones web experimentales. Es lo que
  necesita YouTube. Solo reproduce donde hay backend GStreamer (Linux); con el backend vacío
  `MediaSource.isTypeSupported()` responde `false` y las webs usan su alternativa.
- Cada rebase sube la rama con `--force-with-lease` y deja una etiqueta
  `ferrosurf-<fecha>-<upstream>` en la nueva cabeza, para que los `rev` fijados por commits
  antiguos de FerroSurf sigan existiendo.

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
# 1. Rebasar el fork sobre servo/servo (necesita permiso de escritura en FerroServo por SSH):
.github/scripts/ferroservo-rebase.sh            # sobre el último servo/servo main
.github/scripts/ferroservo-rebase.sh <sha>      # o sobre un commit concreto
# 2. Fijar FerroSurf a la nueva cabeza de `ferrosurf`:
.github/scripts/servo-bump.sh                   # cabeza de FerroServo ferrosurf
.github/scripts/servo-bump.sh <sha>             # o un commit concreto del fork
cargo build -p ferrosurf && cargo clippy --all-targets -- -D warnings && cargo test --workspace
```

`servo-bump.sh` cambia el `rev` de las dos entradas en `crates/ferrosurf/Cargo.toml` y ejecuta
`cargo update -p servo`, que solo vuelve a resolver los paquetes de Servo (y lo que su nuevo
manifiesto exija, como otra revisión de stylo); el resto de `Cargo.lock` no cambia.

Si el rebase tiene conflictos, el script lo cancela y lista los archivos. Se resuelve a mano en un
clon de FerroServo (`git rebase --onto <upstream> <base> ferrosurf`), se sube con
`--force-with-lease`, se etiqueta la cabeza nueva y se ejecuta `servo-bump.sh`.

## Actualización automática

`.github/workflows/servo-bump.yml` se ejecuta cada lunes (y a mano con *Run workflow*,
opcionalmente con un `rev`):

1. Parte de `development`, rebasa FerroServo con `ferroservo-rebase.sh` (sobre el último
   servo/servo `main` o el `rev` indicado), ejecuta `servo-bump.sh` con la cabeza resultante y,
   si hay un commit nuevo, lo sube a la rama fija `chore/servo-bump` (forzando) y abre o
   actualiza un PR hacia `development`. Un conflicto en el rebase hace fallar el workflow.
2. Los push y PR hechos con `GITHUB_TOKEN` **no disparan** otros workflows (`push` /
   `pull_request`), así que el CI no arrancaría solo. La excepción documentada es
   `workflow_dispatch`: el workflow lanza `ci.yml` por `workflow_dispatch` sobre
   `chore/servo-bump`. Esas ejecuciones quedan asociadas al commit del PR y aparecen como sus
   checks. Para repetirlas: *Actions → CI → Run workflow → rama `chore/servo-bump`*.
3. Si el CI sale en rojo, la API de Servo cambió: se arregla en esa misma rama antes de fusionar.

Permisos del workflow: `contents: write` (push de la rama), `pull-requests: write` (PR) y
`actions: write` (lanzar el CI). Necesita el secreto `FERROSERVO_DEPLOY_KEY`: la clave privada
de una deploy key **con escritura** en FerroApps/FerroServo (*FerroServo → Settings → Deploy
keys*), para subir la rama rebasada y su etiqueta.
