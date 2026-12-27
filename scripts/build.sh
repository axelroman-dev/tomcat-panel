#!/usr/bin/env bash
# Compila Tomcat Panel para Linux y Windows desde Linux, y deja los ejecutables en dist/.
# Uso: scripts/build.sh [opciones]   (scripts/build.sh --help para ver las opciones)
set -euo pipefail

cd "$(dirname "$0")/.."

LINUX_TARGET=x86_64-unknown-linux-gnu
MUSL_TARGET=x86_64-unknown-linux-musl
WINDOWS_TARGET=x86_64-pc-windows-gnu
MINGW_GCC=x86_64-w64-mingw32-gcc
# DLL que trae cualquier Windows: el .exe no debe pedir otras.
WINDOWS_DLLS="advapi32 api-ms-win-core-synch-l1-2-0 bcrypt bcryptprimitives crypt32 gdi32 iphlpapi kernel32 msvcrt ncrypt ntdll ole32 oleaut32 pdh powrprof psapi secur32 shell32 user32 userenv ws2_32"

build_linux=0
build_musl=0
build_windows=0
run_tests=0
clean=0
allow_dirty=1
out=dist

usage() {
  cat <<'TXT'
Compila Tomcat Panel y deja los ejecutables en dist/.

Uso: scripts/build.sh [opciones]

Qué compilar (se pueden combinar; sin ninguna, Linux y Windows):
  -l, --linux        el ejecutable de Linux (x86_64), enlazado a la glibc de este equipo:
                     solo corre en distribuciones con esa glibc o más nueva
  -m, --musl         el ejecutable de Linux estático (musl): corre en cualquier
                     distribución, también las antiguas. El recomendado para servidores
  -w, --windows      el ejecutable de Windows (x86_64, con MinGW)
  -a, --all          los tres

Opciones:
  -t, --test         corre las pruebas antes de compilar; si fallan, no compila
  -c, --clean        borra lo compilado antes, para empezar de cero
  -s, --strict       no compila si hay cambios sin commit
  -o, --out CARPETA  dónde dejar los ejecutables (por defecto dist/)
  -h, --help         muestra esta ayuda

Ejemplos:
  scripts/build.sh                 Linux y Windows
  scripts/build.sh -w              solo el de Windows
  scripts/build.sh -m -w           para servidores: Linux estático y Windows
  scripts/build.sh --test --strict para publicar una versión
TXT
}

# Mensajes con color solo si la salida es una terminal.
if [ -t 1 ]; then R=$'\e[31m' G=$'\e[32m' Y=$'\e[33m' B=$'\e[1m' N=$'\e[0m'; else R='' G='' Y='' B='' N=''; fi
step() { printf '\n%s==> %s%s\n' "$B" "$1" "$N"; }
ok()   { printf '  %s✓%s %s\n' "$G" "$N" "$1"; }
warn() { printf '  %s!%s %s\n' "$Y" "$N" "$1"; }
fail() { printf '%sError:%s %s\n' "$R" "$N" "$1" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    -l|--linux) build_linux=1 ;;
    -m|--musl) build_musl=1 ;;
    -w|--windows) build_windows=1 ;;
    -a|--all) build_linux=1; build_musl=1; build_windows=1 ;;
    -t|--test) run_tests=1 ;;
    -c|--clean) clean=1 ;;
    -s|--strict) allow_dirty=0 ;;
    -o|--out)
      [ $# -ge 2 ] && [ -n "$2" ] || fail "--out necesita una carpeta."
      out="$2"; shift ;;
    --out=*) out="${1#--out=}"; [ -n "$out" ] || fail "--out necesita una carpeta." ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; echo >&2; fail "opción desconocida: $1" ;;
  esac
  shift
done
if [ $build_linux -eq 0 ] && [ $build_musl -eq 0 ] && [ $build_windows -eq 0 ]; then build_linux=1; build_windows=1; fi

# ---------- Validaciones antes de compilar ----------

step "Revisando lo necesario"
[ "$(uname -s)" = Linux ] || fail "este script corre en Linux. En Windows usa: cargo build --release"
[ "$(uname -m)" = x86_64 ] || warn "este equipo es $(uname -m): el ejecutable de Linux se compila para x86_64 igual."
command -v cargo >/dev/null || fail "falta Rust. Instálalo desde https://rustup.rs"
command -v rustup >/dev/null || fail "falta rustup, que instala los destinos de Windows y Linux. Instálalo desde https://rustup.rs"
ok "Rust $(rustc --version | cut -d' ' -f2)"

version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$version" ] || fail "no encontré la versión en Cargo.toml."
ok "Tomcat Panel $version"

installed=$(rustup target list --installed)
need_target() {
  echo "$installed" | grep -qx "$1" || fail "falta el destino $1 de Rust. Instálalo con: rustup target add $1"
}
[ $build_linux -eq 1 ] && need_target "$LINUX_TARGET" && ok "destino de Linux ($LINUX_TARGET)"
if [ $build_musl -eq 1 ]; then
  need_target "$MUSL_TARGET"
  if ! command -v musl-gcc >/dev/null; then
    hint="instala musl-gcc"
    command -v dnf >/dev/null && hint="instálalo con: sudo dnf install musl-gcc musl-devel"
    command -v apt >/dev/null && hint="instálalo con: sudo apt install musl-tools"
    fail "falta el compilador de musl (musl-gcc): $hint"
  fi
  ok "destino de Linux estático ($MUSL_TARGET) y musl-gcc"
fi
if [ $build_windows -eq 1 ]; then
  need_target "$WINDOWS_TARGET"
  if ! command -v "$MINGW_GCC" >/dev/null; then
    hint="instala MinGW"
    command -v dnf >/dev/null && hint="instálalo con: sudo dnf install mingw64-gcc mingw64-winpthreads-static"
    command -v apt >/dev/null && hint="instálalo con: sudo apt install gcc-mingw-w64-x86-64"
    fail "falta el compilador de Windows ($MINGW_GCC): $hint"
  fi
  ok "destino de Windows ($WINDOWS_TARGET) y MinGW"
fi

if command -v git >/dev/null && git rev-parse --git-dir >/dev/null 2>&1; then
  commit=$(git rev-parse --short HEAD)
  if [ -n "$(git status --porcelain)" ]; then
    [ $allow_dirty -eq 1 ] || fail "hay cambios sin commit (--strict). Haz el commit o quita --strict."
    warn "hay cambios sin commit: el ejecutable no corresponde exactamente a $commit"
  else
    ok "código en el commit $commit, sin cambios pendientes"
  fi
fi

# Espacio libre: una compilación de cero ocupa varios GB en target/.
free_gb=$(df -Pk . | awk 'NR==2 {print int($4/1048576)}')
[ "$free_gb" -ge 3 ] || warn "quedan ${free_gb} GB libres: puede no alcanzar para compilar."

mkdir -p "$out" || fail "no pude crear la carpeta $out"
[ -w "$out" ] || fail "no puedo escribir en $out"

# ---------- Compilar ----------

if [ $clean -eq 1 ]; then
  step "Borrando lo compilado"
  cargo clean
fi

if [ $run_tests -eq 1 ]; then
  step "Corriendo las pruebas"
  cargo test --release -q || fail "las pruebas fallaron: no compilo."
  ok "pruebas bien"
fi

built=()

if [ $build_linux -eq 1 ]; then
  step "Compilando para Linux"
  cargo build --release --target "$LINUX_TARGET"
  src="target/$LINUX_TARGET/release/tomcat-panel"
  dst="$out/tomcat-panel-$version-linux-x86_64"
  cp "$src" "$dst"
  # Validar: que sea un ejecutable de Linux y qué glibc pide como mínimo.
  file -b "$dst" | grep -q "ELF 64-bit.*x86-64" || fail "$dst no es un ejecutable de Linux x86_64."
  if command -v objdump >/dev/null; then
    glibc=$(objdump -T "$dst" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 | sed 's/GLIBC_//')
    ok "pide glibc $glibc o más nueva: corre en distribuciones con esa versión o superior"
    warn "para servidores con una distribución más antigua, usa --musl"
  fi
  "$dst" --help >/dev/null 2>&1 || fail "$dst no arranca en este equipo."
  ok "arranca"
  built+=("$dst")
fi

if [ $build_musl -eq 1 ]; then
  step "Compilando para Linux estático (musl)"
  CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target "$MUSL_TARGET"
  src="target/$MUSL_TARGET/release/tomcat-panel"
  dst="$out/tomcat-panel-$version-linux-x86_64-musl"
  cp "$src" "$dst"
  file -b "$dst" | grep -q "ELF 64-bit.*x86-64" || fail "$dst no es un ejecutable de Linux x86_64."
  file -b "$dst" | grep -qE "statically linked|static-pie linked" || fail "$dst no quedó estático: dependería de las bibliotecas del servidor."
  ok "estático: no depende de la glibc del servidor"
  "$dst" --help >/dev/null 2>&1 || fail "$dst no arranca en este equipo."
  ok "arranca"
  built+=("$dst")
fi

if [ $build_windows -eq 1 ]; then
  step "Compilando para Windows"
  cargo build --release --target "$WINDOWS_TARGET"
  src="target/$WINDOWS_TARGET/release/tomcat-panel.exe"
  dst="$out/tomcat-panel-$version-windows-x86_64.exe"
  cp "$src" "$dst"
  # Validar: que sea un .exe de 64 bits y que solo pida DLL de Windows.
  file -b "$dst" | grep -q "PE32+ executable.*x86-64" || fail "$dst no es un ejecutable de Windows de 64 bits."
  ok "ejecutable de Windows de 64 bits"
  objdump=$(command -v x86_64-w64-mingw32-objdump || command -v objdump || true)
  if [ -n "$objdump" ]; then
    extra=""
    for dll in $("$objdump" -p "$dst" | sed -n 's/.*DLL Name: //p' | tr 'A-Z' 'a-z' | sed 's/\.dll$//' | sort -u); do
      case " $WINDOWS_DLLS " in *" $dll "*) ;; *) extra="$extra $dll.dll" ;; esac
    done
    [ -z "$extra" ] || fail "el .exe pide DLL que no vienen con Windows:$extra. Revisa que MinGW enlace estático (mingw64-winpthreads-static)."
    ok "solo usa DLL que vienen con Windows"
  else
    warn "no encontré objdump: no pude revisar las DLL que pide."
  fi
  if command -v wine >/dev/null; then
    wine "$dst" --help >/dev/null 2>&1 && ok "arranca con Wine" || warn "no arrancó con Wine (puede ser Wine, no el panel)."
  fi
  built+=("$dst")
fi

# ---------- Resumen ----------

step "Listo"
# Las sumas cubren todos los ejecutables de esta versión que hay en la carpeta, no solo los de ahora.
(cd "$out" && sha256sum tomcat-panel-"$version"-* > SHA256SUMS.txt)
for f in "${built[@]}"; do
  printf '  %s  (%s)\n' "$(realpath "$f")" "$(du -h "$f" | cut -f1)"
done
printf '  %s  (sumas SHA-256, para comprobar la copia)\n' "$(realpath "$out/SHA256SUMS.txt")"
