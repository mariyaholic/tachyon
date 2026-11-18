#!/bin/bash
# Runs the workspace tests as Windows binaries under Wine on a Linux host, then builds the
# release binaries for manual smoke runs (see WORKSTACK.md "Verification").
#
# Needs: gcc-mingw-w64-x86-64, the x86_64-pc-windows-gnu Rust target, wine64 (Wine 9).
# Wine is not Windows: it has no USN journal, no LocalSystem profile, and its `mklink /J` makes
# nothing, so the two junction tests in crates/app/tests/contract.rs fail here by design.
set -euo pipefail
cd "$(dirname "$0")/.."

PREFIX="${WINEPREFIX:-${TMPDIR:-/tmp}/tachyon-wine}"
RUNNER="$PREFIX-run.sh"

# Wine aborts at start under some sandbox environment variables, so the runner starts it with
# a minimal environment. LANG must be UTF-8 or Wine cannot create non-ASCII file names.
cat > "$RUNNER" <<RUN
#!/bin/bash
exec env -i LANG=C.UTF-8 LC_ALL=C.UTF-8 HOME="\$HOME" PATH=/usr/bin:/bin \\
  WINEPREFIX="$PREFIX" WINEDEBUG=-all \${UIKA_HOME:+UIKA_HOME=\$UIKA_HOME} \\
  \${DISPLAY:+DISPLAY=\$DISPLAY} /usr/lib/wine/wine64 "\$@"
RUN
chmod +x "$RUNNER"
[ -d "$PREFIX" ] || "$RUNNER" wineboot -i >/dev/null 2>&1 || true

CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER="$RUNNER" \
  cargo test --workspace --target x86_64-pc-windows-gnu --no-fail-fast "$@" || status=$?
cargo build --release --workspace --target x86_64-pc-windows-gnu
echo "runner for manual runs: $RUNNER target/x86_64-pc-windows-gnu/release/tachyon.exe ..."
exit "${status:-0}"
