#!/usr/bin/env bash
#
# Checks the language packs.
#
# English is the reference: it is embedded in the binary with `include_str!` and
# is what every other language falls through to. A key that is asked for but not
# defined is drawn as its own name, and a key defined in English but not in
# another pack is drawn in English inside that language - both look like bugs to
# whoever sees them, and neither fails a build.
#
# Five things are checked:
#
#   1. every key the code asks for - through `tr`, `tr_args` or a control's
#      `name(...)` - is defined in English;
#   2. every English key is defined in each pack beside it;
#   3. no pack defines the same key twice;
#   4. no value has swallowed another `name =` definition - a paste accident
#      once doubled a whole line inside its own value, which Fluent takes as
#      text and draws as the key name in the UI. The key still appears once,
#      so checks 1-3 cannot see it. An identifier starting with a digit is
#      deliberately not matched, so `attempts (0 = forever)` stays legal.
#   5. no key is dead weight: every English key is asked for by the code (as a
#      quoted literal, which also covers the labels core returns) or used inside
#      another message. A key nobody draws gets copied into every new pack and
#      drifts out of date.
#
# Usage: scripts/check-i18n.sh   (exits non-zero when something is wrong)
set -u
cd "$(dirname "$0")/.."

EN=crates/monitor_i18n/langs/en.ftl
STATUS=0

keys_of() {
    grep -oE '^[a-z0-9-]+ *=' "$1" | sed -E 's/ *=$//' | sort -u
}

report() {
    echo "$1"
    sed 's/^/  /' "$2"
    STATUS=1
}

USED=$(mktemp)
EN_KEYS=$(mktemp)
MISSING=$(mktemp)
REFERENCED=$(mktemp)
UNUSED=$(mktemp)
trap 'rm -f "$USED" "$EN_KEYS" "$MISSING" "$REFERENCED" "$UNUSED"' EXIT

# 1. What the code asks for, against English. `this-key-does-not-exist` is a
#    deliberate fixture of monitor_i18n's own tests, not a key anyone draws.
#    A key is not always the first argument of a literal `tr("...")`: a
#    control's status-line name goes through `name(...)`, and both helpers are
#    called with `if`/`match` arms whose keys sit on later lines. Read whole
#    call bodies across lines so those names are checked too. An unqualified
#    `.name(...)` is deliberately not matched - the platform's thread builder
#    uses one too, and its name is not a translation key.
{
    # Whole call bodies, across lines. The `r#"` filter drops raw JSON
    # fixtures in tests, which are not Fluent lookups; only hyphenated names
    # are taken here, since a variable name inside `tr_args`'s argument list
    # is not a key either.
    grep -rzoE '(tr|tr_args)\([^)]*\)|(self|app)\.name\([^)]*\)' crates --include=*.rs \
        | grep -zv 'r#"' \
        | tr '\0' '\n' \
        | grep -oE '"[a-z][a-z0-9-]*"' \
        | tr -d '"' \
        | grep -E '^[a-z][a-z0-9]*-[a-z0-9-]*[a-z0-9]$'
    # Plain literals also cover the few one-word keys such as `ok`.
    grep -rhoE 'tr(_args)?\("[a-z0-9-]+"' crates --include=*.rs \
        | sed -E 's/.*"([a-z0-9-]+)".*/\1/'
} | sort -u | grep -v '^this-key-does-not-exist$' > "$USED"
keys_of "$EN" > "$EN_KEYS"
comm -23 "$USED" "$EN_KEYS" > "$MISSING"
[ -s "$MISSING" ] && report "asked for by the code, missing from $EN:" "$MISSING"

# 2. Every English key, against each pack beside it.
for PACK in langs/*.ftl; do
    PACK_KEYS=$(mktemp)
    keys_of "$PACK" > "$PACK_KEYS"
    comm -23 "$EN_KEYS" "$PACK_KEYS" > "$MISSING"
    [ -s "$MISSING" ] && report "in $EN, missing from $PACK:" "$MISSING"
    rm -f "$PACK_KEYS"
done

# 3. A key written twice: the last one wins, silently.
for PACK in "$EN" langs/*.ftl; do
    DUPLICATES=$(keys_of "$PACK" | uniq -d)
    [ -n "$DUPLICATES" ] && report "defined twice in $PACK:" <(echo "$DUPLICATES")
done

# 4. A value that has swallowed another `name =` definition. Fluent reads
#    everything after the first `=` as the value, so a line pasted twice -
#    key and all - leaves the second key name visible to the viewer. The key
#    itself is still defined once, so none of the checks above fires. It matches
#    a letter-led identifier followed by `=` inside a value; an identifier
#    starting with a digit is deliberately left alone, which is what keeps the
#    legitimate `attempts (0 = forever)` out of the report.
for PACK in "$EN" langs/*.ftl; do
    SWALLOWED=$(grep -nE '^[a-z0-9-]+ *=.*[A-Za-z][A-Za-z0-9-]* *=' "$PACK" || true)
    [ -n "$SWALLOWED" ] && report "value swallows a key definition in $PACK:" <(echo "$SWALLOWED")
done

# 5. A key nothing asks for. Only hyphenated names are looked for in the code:
#    the few one-word keys are all called through a literal `tr("...")` and are
#    covered by check 1. The message-reference half covers the keys that only
#    appear inside another message's value (`{ layout-editor-merge-title }`).
{
    cat "$USED"
    grep -rhoE '"[a-z][a-z0-9]*-[a-z0-9-]*"' crates src --include=*.rs | tr -d '"'
    # The optional donation dialog is built only when `--cfg juanz` is on, and
    # a checkout may not carry its module; its two keys stay defined for the
    # builds that do, so they are named here rather than looked for. When the
    # module is present, its sources are scanned alongside the rest.
    if [ -d priv ]; then
        grep -rhoE '"[a-z][a-z0-9]*-[a-z0-9-]*"' priv --include=*.rs | tr -d '"'
    fi
    printf '%s\n' about-donate-title about-donate-thanks
    grep -hoE '\{[[:space:]]*[a-z][a-z0-9]*(-[a-z0-9]+)+[[:space:]]*\}' \
        "$EN" langs/*.ftl | sed -E 's/^\{[[:space:]]*//; s/[[:space:]]*\}$//'
} | sort -u > "$REFERENCED"
comm -23 "$EN_KEYS" "$REFERENCED" > "$UNUSED"
[ -s "$UNUSED" ] && report "defined in $EN but no code or message asks for:" "$UNUSED"

[ "$STATUS" -eq 0 ] && echo "i18n: ok"
exit "$STATUS"
