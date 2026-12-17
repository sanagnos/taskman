#!/bin/sh
# Checks the import and close spec (clone_import.qnt). Needs Quint 0.34.0 and Java 21 or newer on
# PATH (clone_import.md says how to get them).
#
#   specs/clone_import_check.sh         the design's properties hold, its observations are reached,
#                                       and its known counterexamples are still found: about 2 hours
#                                       on 8 cores
#   specs/clone_import_check.sh --all   and each rule broken on purpose fails its own property
#
# Runs go one at a time, each with up to SPECS_HEAP of memory (5G unless set), on the checker
# server at SPECS_PORT (8830 unless set). The model checker's working files go to a folder under
# SPECS_TMP, else /dev/shm where there is one, else TMPDIR, and are removed at the end.
set -eu

all=0
case "${1:-}" in
    "") ;;
    --all) all=1 ;;
    *) echo "usage: specs/clone_import_check.sh [--all]" >&2; exit 2 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)
spec="$here/clone_import_test.qnt"

want=0.34.0
have=$(quint --version 2>/dev/null) || {
    echo "clone_import_check.sh: quint isn't on PATH; see specs/clone_import.md" >&2
    exit 2
}
if [ "$have" != "$want" ]; then
    echo "clone_import_check.sh: quint is $have, and the spec is checked with $want" >&2
    exit 2
fi
java=$(java -version 2>&1 | perl -ne 'print $1 if /version "(\d+)/ and !$seen++')
if [ "${java:-0}" -lt 21 ]; then
    echo "clone_import_check.sh: Java 21 or newer is needed (found ${java:-none})" >&2
    exit 2
fi

if [ -n "${SPECS_TMP:-}" ]; then base=$SPECS_TMP
elif [ -d /dev/shm ] && [ -w /dev/shm ]; then base=/dev/shm
else base=${TMPDIR:-/tmp}
fi
work=$(mktemp -d "$base/taskman-specs.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM
# Quint writes TLC's files under TMPDIR and Apalache's under the current folder.
export TMPDIR="$work"
cd "$work"

port=${SPECS_PORT:-8830}
echo "{ \"maxHeap\": \"-Xmx${SPECS_HEAP:-5G}\" }" >heap.json

safety=refsOwned,usersBranchStays,publishedRises,turnEndsKept,importHoldsTip,chargedCoversDisk
safety=$safety,removalEarned,workKept,chargeMatchesDisk

note() { printf '%-22s %-18s %s\n' "$1" "$2" "$3"; }

# verify NAME MODULE FLAGS...: runs the model checker in a folder of its own, its output in
# $work/NAME.log, and leaves "RC SECONDS" in $work/NAME.rc.
verify() {
    name=$1; shift
    mkdir -p "$work/$name.d"
    (
        cd "$work/$name.d"
        start=$(date +%s)
        rc=0
        quint verify --backend tlc --server-endpoint "localhost:$port" --tlc-config "$work/heap.json" \
            --main "$@" "$spec" </dev/null >"$work/$name.log" 2>&1 || rc=$?
        echo "$rc $(( $(date +%s) - start ))" >"$work/$name.rc"
    )
}

states() {
    perl -ne '$n //= $1 if /generated, ([\d,]+) distinct states found, 0 states left/;
        END { $n //= "?"; $n =~ tr/,//d; print $n }' "$1"
}

# The actions that lead to a violation, in order.
trace() {
    perl -ne '
        if (/^State \d+: <\w+?_clone_import_(\w+?)(\(.*?\))? line/) {
            push @t, "$1$2" =~ s{\[(\w+) \|-> \[tag \|-> "UNIT"\]\]}{$1}gr;
        }
        elsif (/^State \d+: Stuttering/) { push @t, "(nothing more)" }
        elsif (/^Back to state (\d+)/) { push @t, "(back to state $1)" }
        END { print "    ", join(", ", @t), "\n" }' "$1"
}

# holds MODULE WHAT FLAGS...: every property checked must hold.
holds() {
    module=$1; what=$2; shift 2
    verify "$module-$what" "$module" "$@"
    read -r rc secs <"$module-$what.rc"
    if [ "$rc" -eq 0 ] && grep -q '^\[ok\]' "$module-$what.log"; then
        note "$module" "$what" "holds: $(states "$module-$what.log") states, ${secs}s"
    else
        note "$module" "$what" "FAILED (it should hold)"
        tail -60 "$module-$what.log"
        echo fail >>failed
    fi
}

# breaks MODULE FLAG PROPERTY [WHY]: the property must fail, with a counterexample.
breaks() {
    module=$1; flag=$2; property=$3
    if [ "$flag" = --temporal ]; then
        verify "$module-$property" "$module" --no-invariant --temporal "$property"
    else
        verify "$module-$property" "$module" --invariant "$property"
    fi
    read -r rc secs <"$module-$property.rc"
    len=$(grep -c '^State [0-9]*:' "$module-$property.log" || true)
    if [ "$rc" -eq 1 ] && grep -q '^\[violation\]' "$module-$property.log"; then
        note "$module" "$property" "fails, as it should: $len states, ${secs}s"
        trace "$module-$property.log"
    else
        note "$module" "$property" "NOT CAUGHT (it should fail)"
        tail -30 "$module-$property.log"
        echo fail >>failed
    fi
}

quint typecheck "$spec"

# The design: safety in the full model (two imports at once, a crash at any step).
holds ok safety --invariant "$safety"
# Each observation, a state that must be reachable, or a property about it would hold idly: the
# checker stops at the first state that reaches it.
for o in $(perl -ne 'print "$1\n" if /^  observation (\w+)/' "$here/clone_import.qnt"); do
    verify "obs-$o" ok --no-invariant --observation "$o"
    read -r rc secs <"obs-$o.rc"
    if [ "$rc" -eq 0 ] && grep -q '^\[observed\]' "obs-$o.log"; then
        note ok "$o" "reached, ${secs}s"
    else
        note ok "$o" "NOT REACHED"
        tail -30 "obs-$o.log"
        echo fail >>failed
    fi
done
# Liveness in the small model: one import at a time besides the close's. A run for each, as the
# checker takes far longer for two or more at once.
holds small wanted --no-invariant --temporal wantedPublished
holds small turns --no-invariant --temporal turnsPublished
holds small close --no-invariant --temporal closeFinishes

# What the design doesn't hold, or holds only as the model reads the spec, each with its
# counterexample (clone_import.md says why).
breaks ok             --invariant refsStopAtClosing
breaks orphans        --invariant workKept
breaks forgetUnlocked --invariant refsOwned

if [ "$all" -eq 1 ]; then
    breaks acceptAny             --invariant removalEarned
    breaks noGCheck              --invariant publishedRises
    breaks noReread              --invariant refsOwned
    breaks edgeCounter           --invariant turnEndsKept
    breaks crashLosesWanted      --invariant turnEndsKept
    breaks noCheck               --invariant workKept
    breaks followBlind           --invariant usersBranchStays
    breaks lateG                 --invariant importHoldsTip
    breaks smallCrashLosesWanted --temporal turnsPublished
    breaks smallPollOnce         --temporal wantedPublished
    breaks noSettle              --invariant chargeMatchesDisk
    breaks addOnSettle           --invariant chargeMatchesDisk
fi

if [ -e failed ]; then
    echo "clone_import_check.sh: FAILED" >&2
    exit 1
fi
echo "clone_import_check.sh: all good"
