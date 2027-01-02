#!/bin/sh
set -eu
root=$(dirname "$0")
echo "$*" >> "$root/args"
case "$1" in
  --version) echo '1.2.3 (Claude Code)' ;;
  --help) echo '--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json' ;;
  auth) echo '{"loggedIn":true}' ;;
  *)
    cat > "$root/prompt"
    echo '{"type":"system","subtype":"init","session_id":"test"}'
    if grep -q tool "$root/mode"; then
      echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{}}]}}'
    fi
    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"{\"impact\":\"Requests fail\",\"likely_cause\":\"Upstream timeout\",\"confidence\":\"medium\",\"unknowns\":[\"duration\"],\"first_step\":{\"kind\":\"wake_a_person\",\"text\":\"Page owner\"},\"evidence\":[\"logs\"],\"causes\":[{\"cause\":\"Upstream timeout\",\"supports\":[\"The API check failed.\"],\"contradicts\":[]}]}"}'
    ;;
esac
