#!/usr/bin/env bash
# PROBE: the EXACT type of each method inside `instance Sz a => Sz [a]`.
#
# A deliberate type error prints GHC's expected type, which is the measurement.
# Every case is the same class; only the METHOD whose signature is probed
# changes, so the difference in the answer is the difference in the DECLARATION
# PATTERN (`a` vs `[a]`) and nothing else.
set -u
cd "$(dirname "$0")"
OUT=/tmp/opencode/probe_types
mkdir -p "$OUT"

probe() {
    local label="$1" class_decl="$2" instance_decl="$3"
    printf '%-58s ' "$label"
    cat > "$OUT/Case.hs" <<EOF
module Case where
$class_decl
instance Sz Int where { sz _ = "i"; szL _ = "il" }
$instance_decl
EOF
    local out
    out=$(ghc -XHaskell2010 -fno-code "$OUT/Case.hs" -outputdir "$OUT/o" 2>&1 \
          | grep -E 'Couldn.t match|expected type|actual type' -A2 | head -6)
    if [ -z "$out" ]; then echo "TYPECHECKS"; else echo; printf '%s\n' "$out" | sed 's/^/      /'; fi
}

CLS='class Sz a where { sz :: a -> String; szL :: [a] -> String }'

# `sz`'s declared type is `a -> String`. In instance `Sz [a]` the class variable
# IS `[a]`, so its argument should be `[a]` (a list of elements).
probe "sz in Sz [a]: argument is the INSTANCE type [a]" \
  "$CLS" \
  'instance Sz a => Sz [a] where { sz (x :: Int) = "?" }'

# `szL`'s declared type is `[a] -> String`. If `a` here were the CLASS variable
# (`[a]`), the argument would be `[[a]]`; if it is the PATTERN variable (the
# element), the argument is `[a]`. This case DISTINGUISHES the two readings.
probe "szL in Sz [a]: argument is [a] (element list) or [[a]]?" \
  "$CLS" \
  'instance Sz a => Sz [a] where { szL (x :: Int) = "?" }'
