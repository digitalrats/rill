//! A nested 2-D bounds value must dispatch `Ix` on its COMPONENT type, not on
//! itself.
//!
//! The body of `instance (Ix a, Ix b) => Ix (Tuple2 a b)` calls its own class's
//! `index` on a COMPONENT (`index ((lo1, hi1)) i1`), which for an `Int` component
//! must resolve to `Ix Int`. The defect this file pins: the component's type is
//! still an UNRESOLVED VARIABLE at that inner call, the GIVEN `Ix a` was taken as
//! evidence for `Ix (Tuple2 Var Var)` merely because the variable OCCURS in it,
//! and the instance re-selected ITSELF — forever, until the process died with a
//! stack overflow.
//!
//! MEASURED on GHC 9.10.3 with `-XHaskell2010` as the only flag
//! (`import Data.Ix`):
//!
//! ```text
//! index ((0, 2), (1, 3)) (1, 2)  → 2
//! index ((0, 0), (2, 2)) (2, 1)  → 7
//! ```
//!
//! WHY THIS IS NOT INSIDE `tests/ix.rs`: while the defect is live the binary
//! aborts with a stack overflow BEFORE printing a `test result` line, so the 37
//! tests in `ix.rs` vanish from the gate count instead of failing — a change that
//! merely avoided the overflow would look like 37 passing tests when they had
//! only stopped existing. Keeping the pin in its own small binary makes that
//! silence visible as a missing `test result`, and once it is fixed it is just
//! one more passing test.

mod common;

use crate::arena::Value32 as Value;
use common::*;

#[test]
fn a_nested_index_is_row_major_over_the_components() {
    let world = eval_importing(&["Data.Array"], "", "index ((0, 2), (1, 3)) (1, 2)")
        .expect("must compile and run");
    assert_eq!(
        un_int(&world, &out_value(&world)),
        Some(2),
        "GHC: index ((0, 2), (1, 3)) (1, 2) is 2 — row-major over the two \
         components. A self-selected `Ix (Tuple2 a b)` never terminates."
    );
}
