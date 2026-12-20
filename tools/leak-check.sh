#!/bin/sh
# Fails if private identifiers or secret-shaped strings remain. Run from the repo root.
# Pass the patterns to check in PRIVATE_PATTERNS (a grep -E regex kept outside the repo).
set -u
P='(sk-|ghp_|gho_|xox[bp]-|AKIA)[A-Za-z0-9]{16,}|-----BEGIN [A-Z ]*PRIVATE KEY|192\.168\.[0-9]+\.[0-9]+|100\.(6[5-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]+\.[0-9]+|/home/[a-z]{2,}/'
[ -n "${PRIVATE_PATTERNS:-}" ] && P="$P|$PRIVATE_PATTERNS"
if grep -rnIE "$P" --exclude-dir=.git --exclude-dir=target --exclude=leak-check.sh --exclude=sanitize.py . | grep -vE 'EXAMPLEFAKE|/home/user/'; then
  echo "leak-check: FAIL"; exit 1
fi
echo "leak-check: OK"
