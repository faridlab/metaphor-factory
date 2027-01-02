#!/bin/sh
# Factory starts a private copy named for the tool it replaces.
set -eu
root=${0%/*}
tool=${0##*/}
case "$tool:$1" in
    codex:--version) echo 'codex-cli 0.0.1'; exit 0;;
    codex:login) exit 0;;
    claude:--version) echo '0.0.1 (Claude Code)'; exit 0;;
    claude:--help) echo '--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json'; exit 0;;
    claude:auth) echo '{"loggedIn":true}'; exit 0;;
esac

if test -d "$root/prompts"; then
    log=$(mktemp "$root/prompts/$tool.XXXXXXXX")
    cat > "$log"
    prompt=$(cat "$log")
else
    prompt=$(cat)
fi
case "$prompt" in
    *'Skip edge cases'*) weak=yes;;
    *) weak=no;;
esac

if test "$tool" = codex; then
    echo '{"type":"thread.started","thread_id":"fixture","model":"fixture-writer"}'
    mode=$(cat "$root/mode")
    case " $* " in
        *' --skip-git-repo-check '*) : ;; # Compatibility probe
        *)
            if test -f "$root/proposal.patch"; then
                git apply "$root/proposal.patch"
            elif test "$mode" = escape; then
                echo 'out of scope' > extra.txt
            elif test "$mode" = failing; then
                if test -f guide.md; then echo '# unfinished' > guide.md; else echo '# unfinished' > slug.py; fi
            elif test -f guide.md; then
                printf '# Preview\n\nRun `tool --preview`.\n' > guide.md
                if test "$weak" = no; then echo 'Empty input prints No records.' >> guide.md; fi
            else
                echo 'def slug(text):' > slug.py
                if test "$weak" = yes; then
                    echo "    return text.lower().replace(' ', '-')" >> slug.py
                else
                    echo "    return '-'.join(text.lower().split())" >> slug.py
                fi
            fi;;
    esac
    output='"Done"'
    if test -f "$root/writer.json"; then
        case "$prompt" in
            *'Correct the incomplete handover'*) output=$(cat "$root/return.json");;
            *) output=$(cat "$root/writer.json");;
        esac
    fi
    printf '{"type":"item.completed","item":{"type":"agent_message","text":%s}}\n' "$output"
    if test "$mode" = failing || test -f "$root/proposal.patch"; then
        echo '{"type":"turn.completed"}'
    else
        echo '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":4}}'
    fi
else
    echo '{"type":"system","subtype":"init","session_id":"fixture","model":"fixture-reader"}'
    findings='[]'
    case "$prompt" in
        *'+    return 1 <= number < 100'*)
            line=2
            if test "$weak" = yes; then line=20; fi
            findings='[{"file":"seats.py","line":'"$line"',"severity":"major","category":"correctness","summary":"Upper endpoint excluded","failure_scenario":"Seat 100 is rejected","suggested_fix":"Include the endpoint"}]';;
    esac
    usage='{"input_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":4}'
    criteria=''
    if test -f "$root/criteria.json"; then
        criteria=',"criteria":'$(cat "$root/criteria.json")
    fi
    printf '{"type":"result","subtype":"success","is_error":false,"usage":%s,"total_cost_usd":0.0125,"structured_output":{"summary":"Reviewed","findings":%s%s}}\n' "$usage" "$findings" "$criteria"
fi
