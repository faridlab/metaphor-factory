#!/bin/sh
set -eu
test "$1 $2" = "-W fixture"
shift 2
printf '%s\n' "$*" >> calls
case "$1 $2" in
  "workspace current") echo "fixture $PWD/repo" ;;
  "list "*)
    if test -f body; then
      grep -F "$(echo "$2" | cut -d '"' -f 2)" body >/dev/null
      printf '#1 backlog Fault\n1 issue\n'
    else echo '0 issues'; fi ;;
  "issue new")
    shift 2
    unexpected() {
      printf "error: unexpected argument '%s' found\n" "$1" >&2
      exit 2
    }
    for option in --kind bug --status backlog; do
      test "${1-}" = "$option" || unexpected "${1-}"
      shift
    done
    if test "${1-}" = "-P"; then
      test "$2" = p0 || unexpected "$2"
      shift 2
    fi
    test "${1-}" = --body || unexpected "${1-}"
    test "$#" = 3 || unexpected "${4-}"
    case "$3" in -*) unexpected "$3";; esac
    test ! -f body
    printf '%s' "$2" > body
    printf 1 >> created
    printf backlog > status
    if test -f crash; then exit 1; fi
    echo "#1 ABCDEFG $3" ;;
  "issue show") cat body; echo; if test -f comments; then sed 's/^/  /' comments; fi ;;
  "ai page")
    printf '{"schema":"dit.issue-context","version":1,"issue":{"id":"0000000000ABCDEFG000000000","number":1,"status":"%s"}}\n' "$(cat status)" ;;
  "issue comment") echo "$4" >> comments ;;
  "issue set") test "$4" = status=backlog; printf backlog > status ;;
  *) exit 1 ;;
esac
