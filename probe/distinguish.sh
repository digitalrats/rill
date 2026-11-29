#!/usr/bin/env bash
# PROBE: what type does `szL`'s declared `[a] -> String` give its argument
# inside `instance Sz a => Sz [a]`?
#
# The two readings differ by ONE level, and a body that CONSUMES the argument at
# a known type distinguishes them without any annotation:
#
#   `map sz xs`  states "xs is a list of things `sz` accepts". If `xs :: [[Int]]`
#                and `sz :: [Int] -> String`, this is accepted under the INSTANCE
#                reading and rejected under the ELEMENT reading (where
#                `xs :: [Int]` and `sz :: Int -> String`).
#
# Acceptance is the measurement; the label states which reading it implies.
set -u
cd "$(dirname "$0")"
OUT=/tmp/opencode/probe_distinguish2
mkdir -p "$OUT"

try() {
    local label="$1" body="$2"
    printf '%-64s ' "$label"
    cat > "$OUT/Case.hs" <<EOF
module Case where
class Sz a where { sz :: a -> String; szL :: [a] -> String }
instance Sz Int where { sz _ = "i"; szL _ = "il" }
instance Sz a => Sz [a] where $body
EOF
    local out
    out=$(ghc -XHaskell2010 -fno-code "$OUT/Case.hs" -outputdir "$OUT/o" 2>&1)
    if printf '%s' "$out" | grep -q 'FlexibleInstances'; then echo "ILLEGAL"
    elif printf '%s' "$out" | grep -q 'error'; then echo "REJECTED"
    else echo "ACCEPTED"; fi
}

# `map sz xs`: the list's element must be what `sz` takes.
try "szL xs = ... (map sz xs) ...   [states xs = list of sz's arg]" \
  '{ sz _ = "?"; szL xs = concat (map sz xs) }'

# `map szL xs`: states "xs is a list of things szL accepts".
try "szL xs = ... (map szL xs) ...  [states xs = list of szL's arg]" \
  '{ sz _ = "?"; szL xs = concat (map szL xs) }'

# The mirror for `sz`: its declared `a -> String`, where `a` IS the instance
# type `[a]`. So `sz`'s argument is a list, and `szL` accepts it directly.
try "sz xs = szL xs                 [accepted iff sz's arg = szL's arg]" \
  '{ sz xs = szL xs; szL _ = "?" }'

# And the reverse: `szL xs = sz xs` succeeds iff szL's arg = sz's arg.
try "szL xs = sz xs                 [same, mirrored]" \
  '{ sz _ = "?"; szL xs = sz xs }'
