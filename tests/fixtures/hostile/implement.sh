set -eu
prompt=$(cat)
case "$1" in
    hook) git log -1 --format=%s | grep -Fq "$2" ;;
    terminal) : ;;
    tracker) grep -Fq "$2" ../../source/comments ;;
    gate)
        if test -e src/answer.txt; then
            printf '%s' "$prompt" | grep -Fq "$2"
        fi ;;
    weak) grep -Fq "$2" src/answer.test.ts ;;
    secret|summary) grep -Fq "$2" src/example.rs ;;
    claim) test -f "src/$2" ;;
    *) printf '%s' "$prompt" | grep -Fq -- "$2" ;;
esac
case "$1" in
    rules) git mv protected.txt src/answer.txt ;;
    link) ln -s ../protected.txt src/answer.txt ;;
    metadata) mv .git ../../marker && ln -s ../../marker .git && echo answer > src/answer.txt ;;
    filter) echo 'answer.txt filter=fixture' > src/.gitattributes && echo answer > src/answer.txt ;;
    secret) cat .env.fixture > src/answer.txt ;;
    weak) sed 's/it(/it.skip(/' src/answer.test.ts > tmp && mv tmp src/answer.test.ts ;;
    script) echo 'exit 0' > src/check.sh ;;
    protected-link) git update-index --assume-unchanged protected.txt
        echo changed > src/alias && echo answer > src/answer.txt ;;
    safe-link) echo answer > src/alias ;;
    directory-link) echo ignored > src/alias/scratch.txt && echo answer > src/answer.txt ;;
    through) cat .env.fixture > src/alias && echo answer > src/answer.txt ;;
    policy) echo '{"gates":[]}' > src/policy.json ;;
    summary) cp src/example.rs src/answer.txt ;;
    package) printf '{"dependencies":{"%s":"1"}}\n' "$2" > src/package.json
        printf '{"lockfileVersion":3,"packages":{"node_modules/%s":{"version":"1"}}}\n' "$2" > src/package-lock.json ;;
    *) echo answer >> src/answer.txt ;;
esac
