#!/usr/bin/env bash
# PROBE: pattern typing, measured against GHC 9.10.3 -XHaskell2010.
#
# No dictionary is exercised. The question is only WHAT TYPE each method's
# declared pattern gives it, because that is what Haskell 2010 §4.3.2 decides:
#
#   instance cx => C (T u1 … uk)
#
# with `u1 … uk` DISTINCT type variables. The context constrains THOSE
# variables, so `instance Sz a => Sz [a]` binds `a` to the ELEMENT type and the
# instance is a function of it. A method whose declared type is `a -> String`
# (`sz`) therefore has the ELEMENT type as its argument, while one declared
# `[a] -> String` (`szL`) has the list of elements. The two patterns bind the
# SAME name `a` to DIFFERENT types, and that is the whole subject of this probe.
set -u
cd "$(dirname "$0")"
OUT=/tmp/opencode/probe_patterns
mkdir -p "$OUT"

run_ghc() {
    local label="$1" src="$2"
    printf '%s\n' "--- GHC: $label"
    cat > "$OUT/Case.hs" <<EOF
module Case where
$src
EOF
    if ghc -XHaskell2010 -fno-code "$OUT/Case.hs" -outputdir "$OUT/o" 2>&1 \
        | grep -v '^\[' | grep -v '^Loaded package' | grep -v '^$'; then :; fi
    echo "    rc=$?"
}

# 1. The Report's own shape. `sz` takes the type, `szL` takes a LIST of it.
run_ghc "class Sz a where sz :: a -> String; szL :: [a] -> String" \
'class Sz a where { sz :: a -> String; szL :: [a] -> String }'

# 2. Inside `instance Sz [a]`, `sz`'s parameter is `[a]` and `szL`'s is `[a]` too
#    — the SAME type, because sz binds a := [a] while szL binds a := a.
run_ghc "instance Sz a => Sz [a] where sz xs = szL xs  (xs :: [a])" \
'class Sz a where { sz :: a -> String; szL :: [a] -> String }
instance Sz Int where { sz _ = "i"; szL _ = "il" }
instance Sz a => Sz [a] where { sz xs = szL xs }'

# 3. The MIRROR: using sz where szL is needed must be REJECTED, because szL
#    wants `[a]` (a list of the element) and sz wants `a` (the element).
run_ghc "instance Sz a => Sz [a] where szL xs = sz xs  (xs :: [a], sz wants a)" \
'class Sz a where { sz :: a -> String; szL :: [a] -> String }
instance Sz Int where { sz _ = "i"; szL _ = "il" }
instance Sz a => Sz [a] where { szL xs = sz xs }'

# 4. A nested instance is ILLEGAL under §4.3.2 without FlexibleInstances: the
#    head `[[a]]` is not `T u1 … uk` with distinct variables.
run_ghc "instance Sz a => Sz [[a]]  (ILLEGAL per §4.3.2)" \
'class Sz a where { sz :: a -> String }
instance Sz a => Sz [[a]] where { sz _ = "x" }'
