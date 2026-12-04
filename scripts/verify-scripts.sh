#!/bin/sh
# verify-scripts.sh - check the installer scripts before a release.
#
# Windows batch files and VBScript are read by cmd.exe / wscript, which do not
# tolerate the two mistakes this project has actually shipped before:
#   1. non-ASCII bytes in a .cmd (the console code page splits multi-byte lines
#      and cmd tries to run the fragments),
#   2. LF line endings (works on modern Windows, but violates docs/BUILD.md and
#      hides the real cause when a broken script is blamed).
# The shell scripts are checked with sh -n so a syntax error fails here rather
# than on a user's machine.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

python - <<'PY'
import glob
import sys

fail = 0
for f in sorted(glob.glob('scripts/*.cmd') + glob.glob('scripts/*.vbs')):
    b = open(f, 'rb').read()
    crlf = b.count(b'\r\n')
    lone = b.count(b'\n') - crlf
    bad = [i for i, c in enumerate(b) if c > 126 or (c < 32 and c not in (9, 10, 13))]
    problems = []
    if crlf == 0:
        problems.append('no CRLF at all (the file uses LF)')
    if lone:
        problems.append('%d LF line ending(s) without CR' % lone)
    if bad:
        problems.append('%d non-ASCII/control byte(s), first at offset %d' % (len(bad), bad[0]))
    if problems:
        print('FAIL %-30s %s' % (f, '; '.join(problems)))
        fail = 1
    else:
        print('ok   %-30s CRLF=%-4d ascii' % (f, crlf))
sys.exit(1 if fail else 0)
PY
status=$?

for f in scripts/*.sh; do
  [ -e "$f" ] || continue
  if sh -n "$f" 2>/dev/null; then
    printf 'ok   %-30s syntax\n' "$f"
  else
    printf 'FAIL %-30s syntax\n' "$f"
    sh -n "$f" || true
    status=1
  fi
done

if [ "$status" -ne 0 ]; then
  echo
  echo "script verification failed"
  exit 1
fi

echo
echo "all scripts look right"