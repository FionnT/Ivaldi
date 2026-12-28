#!/bin/bash
# cargo-xwin uses clang-cl and passes MSVC-style `/imsvc <dir>` include flags.
# On Windows ARM64, ring's build script switches to the GNU `clang` driver for
# its C fallback while those flags remain in CFLAGS. Translate them so both
# drivers work; keep clang-cl invocations in clang-cl mode.
if [ "${0##*/}" = "clang-cl" ]; then
  exec /usr/bin/clang --driver-mode=cl "$@"
fi

args=()
while (($#)); do
  case "$1" in
    /imsvc)
      shift
      args+=(-isystem "$1")
      ;;
    /imsvc*)
      args+=(-isystem "${1#/imsvc}")
      ;;
    *)
      args+=("$1")
      ;;
  esac
  shift
done

exec /usr/bin/clang "${args[@]}"
