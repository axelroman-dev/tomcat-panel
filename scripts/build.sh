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
doctor=0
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
  -d, --doctor       solo revisa qué está instalado y qué falta, sin compilar.
                     Sin destinos revisa lo necesario para los tres
  -h, --help         muestra esta ayuda

Ejemplos:
  scripts/build.sh -d              qué falta instalar para compilar todo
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
    -d|--doctor) doctor=1 ;;
    -o|--out)
      [ $# -ge 2 ] && [ -n "$2" ] || fail "--out necesita una carpeta."
      out="$2"; shift ;;
    --out=*) out="${1#--out=}"; [ -n "$out" ] || fail "--out necesita una carpeta." ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; echo >&2; fail "opción desconocida: $1" ;;
  esac
  shift
done
# --doctor sin destinos revisa lo necesario para los tres; compilar sin destinos es Linux y Windows.
if [ $build_linux -eq 0 ] && [ $build_musl -eq 0 ] && [ $build_windows -eq 0 ]; then
  build_linux=1; build_windows=1
  [ $doctor -eq 0 ] || build_musl=1
fi

# ---------- Validaciones antes de compilar ----------

# Revisa todo sin detenerse y al final muestra la lista completa, como "flutter doctor":
# así se ve de una vez todo lo que falta, cada cosa con el comando para instalarla.
step "Revisando lo necesario"
[ "$(uname -s)" = Linux ] || fail "este script corre en Linux. En Windows usa: scripts\\build.ps1"
missing=0
check_ok()   { printf '  %s[✓]%s %s\n' "$G" "$N" "$1"; }
check_warn() { printf '  %s[!]%s %s\n' "$Y" "$N" "$1"; }
check_missing() {
  printf '  %s[✗]%s %s\n' "$R" "$N" "$1"; shift
  for line in "$@"; do printf '      → %s\n' "$line"; done
  missing=$((missing + 1))
}
# Comando para instalar un paquete según la distribución: pkg_hint "paquetes dnf" "paquetes apt".
pkg_hint() {
  if command -v dnf >/dev/null; then echo "sudo dnf install $1"
  elif command -v apt >/dev/null; then echo "sudo apt install $2"
  else echo "instala: $2 (nombres de Debian/Ubuntu)"; fi
}

[ "$(uname -m)" = x86_64 ] || check_warn "este equipo es $(uname -m): el ejecutable de Linux se compila para x86_64 igual."

has_cargo=0; has_rustup=0
command -v cargo >/dev/null && has_cargo=1
command -v rustup >/dev/null && has_rustup=1
if [ $has_cargo -eq 1 ]; then check_ok "Rust $(rustc --version | cut -d' ' -f2)"
else check_missing "Rust (cargo)" "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   (o desde https://rustup.rs)"; fi
[ $has_rustup -eq 1 ] || [ $has_cargo -eq 0 ] || check_missing "rustup, que instala los destinos de Windows y Linux" "https://rustup.rs"

version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
if [ -n "$version" ]; then check_ok "Tomcat Panel $version"
else check_missing "la versión en Cargo.toml" 'revisa que Cargo.toml tenga una línea version = "x.y.z"'; fi

# Sin rustup no se puede preguntar qué destinos hay: se dan por faltantes, con su comando.
installed=""
[ $has_rustup -eq 1 ] && installed=$(rustup target list --installed)
check_target() {
  if echo "$installed" | grep -qx "$1"; then check_ok "destino de $2 ($1)"
  else check_missing "destino de $2 ($1)" "rustup target add $1"; fi
}

[ $build_linux -eq 1 ] && check_target "$LINUX_TARGET" "Linux"
if [ $build_musl -eq 1 ]; then
  check_target "$MUSL_TARGET" "Linux estático"
  if command -v musl-gcc >/dev/null; then check_ok "compilador de musl (musl-gcc)"
  else check_missing "compilador de musl (musl-gcc), para el de Linux estático" "$(pkg_hint "musl-gcc musl-devel" "musl-tools")"; fi
fi
if [ $build_windows -eq 1 ]; then
  check_target "$WINDOWS_TARGET" "Windows"
  if command -v "$MINGW_GCC" >/dev/null; then check_ok "compilador de Windows ($MINGW_GCC)"
  else check_missing "compilador de Windows ($MINGW_GCC)" "$(pkg_hint "mingw64-gcc mingw64-winpthreads-static" "gcc-mingw-w64-x86-64")"; fi
  if command -v x86_64-w64-mingw32-objdump >/dev/null || command -v objdump >/dev/null; then check_ok "objdump, para revisar las DLL que pide el .exe"
  else check_warn "sin objdump: no se podrán revisar las DLL que pide el .exe ($(pkg_hint binutils binutils))"; fi
  command -v wine >/dev/null && check_ok "Wine, para probar que el .exe arranque"
fi
if [ $build_linux -eq 1 ] || [ $build_musl -eq 1 ] || [ $build_windows -eq 1 ]; then
  if command -v file >/dev/null; then check_ok "file, para revisar los ejecutables"
  else check_missing "file, para revisar los ejecutables" "$(pkg_hint file file)"; fi
fi

if command -v git >/dev/null && git rev-parse --git-dir >/dev/null 2>&1; then
  commit=$(git rev-parse --short HEAD)
  if [ -n "$(git status --porcelain)" ]; then
    if [ $allow_dirty -eq 1 ]; then check_warn "hay cambios sin commit: el ejecutable no corresponde exactamente a $commit"
    else check_missing "código sin cambios pendientes (--strict), en el commit $commit" "haz el commit o quita --strict"; fi
  else
    check_ok "código en el commit $commit, sin cambios pendientes"
  fi
fi

# Espacio libre: una compilación de cero ocupa varios GB en target/.
free_gb=$(df -Pk . | awk 'NR==2 {print int($4/1048576)}')
if [ "$free_gb" -ge 3 ]; then check_ok "$free_gb GB libres"
else check_warn "quedan ${free_gb} GB libres: puede no alcanzar para compilar."; fi

# La carpeta de salida solo se crea si se va a compilar.
if [ $doctor -eq 0 ]; then
  if mkdir -p "$out" 2>/dev/null && [ -w "$out" ]; then check_ok "carpeta de salida $out"
  else check_missing "carpeta de salida $out: no pude crearla o escribir en ella" "usa otra con --out CARPETA"; fi
fi

echo
if [ $missing -gt 0 ]; then
  if [ $missing -eq 1 ]; then fail "falta 1 cosa (marcada con ✗). Instala lo que falta y vuelve a correr el script."
  else fail "faltan $missing cosas (marcadas con ✗). Instala lo que falta y vuelve a correr el script."; fi
fi
if [ $doctor -eq 1 ]; then printf '  %sEstá todo lo necesario para compilar.%s\n' "$G" "$N"; exit 0; fi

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
