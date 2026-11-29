#!/usr/bin/env bash
# Offline check of deploy/init-journal.sh with mock aws and logkeeper commands.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir -p "$root/target"
fixture=$(mktemp -d "$root/target/init-journal.XXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
mkdir "$fixture/bin" "$fixture/parameters" "$fixture/credentials"
url="logkeeper+tls://00000000-0000-4000-8000-000000000001@keeper-1.fixture.internal:5448,00000000-0000-4000-8000-000000000002@keeper-2.fixture.internal:5448,00000000-0000-4000-8000-000000000003@keeper-3.fixture.internal:5448"

cat > "$fixture/bin/aws" <<MOCK
#!/usr/bin/env bash
set -euo pipefail
name=\$(sed -n 's/.*--name \([^ ]*\).*/\1/p' <<< "\$*" | tr / _)
case "\$1/\$2" in
    ssm/get-parameter) cat "$fixture/parameters/\$name" ;;
    ssm/put-parameter)
        value=\$(sed -n 's/.*--value \([^ ]*\) --overwrite.*/\1/p' <<< "\$*")
        printf '%s\n' "\$value" > "$fixture/parameters/\$name"
        ;;
    *) echo "unexpected aws \$*" >&2; exit 1 ;;
esac
MOCK
cat > "$fixture/bin/logkeeper" <<MOCK
#!/usr/bin/env bash
set -euo pipefail
[[ "\$*" == "journal init --url logkeeper+tls://keeper-1.fixture.internal:5448,keeper-2.fixture.internal:5448,keeper-3.fixture.internal:5448 --tls $fixture/credentials --out "* ]]
printf 'anchor bytes' > "\${@: -1}"
printf '%s\n' "\${LOGKEEPER_URL:-$url}"
MOCK
chmod +x "$fixture/bin/aws" "$fixture/bin/logkeeper"
export PATH="$fixture/bin:$PATH"
cat > "$fixture/init.json" <<'JSON'
{
  "region": "eu-north-1",
  "keeper_endpoints": "logkeeper+tls://keeper-1.fixture.internal:5448,keeper-2.fixture.internal:5448,keeper-3.fixture.internal:5448",
  "journal_url_parameter": "/logkeeper/fixture/journal-url",
  "anchor_parameter": "/logkeeper/fixture/anchor"
}
JSON
reset() {
    printf 'uninitialized\n' > "$fixture/parameters/_logkeeper_fixture_journal-url"
    printf 'uninitialized\n' > "$fixture/parameters/_logkeeper_fixture_anchor"
}

reset
"$root/deploy/init-journal.sh" "$fixture/init.json" "$fixture/credentials" > /dev/null
[[ $(cat "$fixture/parameters/_logkeeper_fixture_journal-url") == "$url" ]]
[[ $(base64 --decode < "$fixture/parameters/_logkeeper_fixture_anchor") == "anchor bytes" ]]
echo "Published the named journal URL and the anchor"

if "$root/deploy/init-journal.sh" "$fixture/init.json" "$fixture/credentials" > /dev/null 2>&1; then
    echo "A second initialization was accepted" >&2
    exit 1
fi
echo "Refused to initialize twice"

reset
if LOGKEEPER_URL="logkeeper+tls://keeper-1.fixture.internal:5448,keeper-2.fixture.internal:5448,keeper-3.fixture.internal:5448" \
    "$root/deploy/init-journal.sh" "$fixture/init.json" "$fixture/credentials" > /dev/null 2>&1; then
    echo "An unnamed journal URL was published" >&2
    exit 1
fi
[[ $(cat "$fixture/parameters/_logkeeper_fixture_journal-url") == uninitialized ]]
echo "Refused to publish an unnamed journal URL"
