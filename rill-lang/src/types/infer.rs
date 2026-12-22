//! Algorithm-W-style inference over scalar types, with bottom-up arity
//! synthesis and combinatorial arity checking.
//!
//! All binding groups (top-level, `where`, `let`) use mutual recursion:
//! every name in the group is visible to every body.

use std::collections::{HashMap, HashSet};

use super::ty::{
    ArrowTy, Block, DataInfo, Kind, ModuleId, NameSpace, PolyTy, Scheme, SchemeState, Subst,
    TypeEntry, TypeEnv, TypeVarId, ValueDecl, ValueTy,
};
use super::unify::unify_value;
use crate::ast::{Decl, Expr, MatchArm, Module, Param, Pattern};
use crate::error::{CompileError, Span};
use crate::mode::Mode;
use crate::reduce::pattern_vars;

/// The typed result of inferring ONE module: its declarations, the schemes
/// they resolved to, and the environment they were resolved in.
///
/// A `Module` is the unit of declaration and of shadowing (Haskell 2010 §5.5.2),
/// and inference types exactly one of them — `infer_module` takes a `Module` and
/// answers with this. A PROGRAM is a module plus a runner; the entry contract
/// (`main : IO t`) belongs to [`crate::ProgramRunner`], not here.
/// ONE dictionary selection the type checker made, with where it was made.
///
/// A RECORD, not a map entry: see
/// [`TypedModule::dict_selections`] for why the span cannot be the identity.
#[derive(Debug, Clone, PartialEq)]
pub struct DictSelection {
    /// The call's span. `position`-like, NOT an identity: one span can carry
    /// several selections of several classes, and several instantiations of the
    /// same one.
    pub span: Span,
    /// The class whose method is called at that span.
    pub class: String,
    /// The dictionary inference selected: a concrete type at a call site, or
    /// `ValueTy::Dict(g)` under a given constraint.
    pub evidence: ValueTy,
}

#[derive(Debug, Clone)]
pub struct TypedModule {
    /// The AST this was inferred from, desugared (foreign-fn combinator operands
    /// bound to signal wires) but otherwise unchanged; the caller's source is
    /// untouched.
    ///
    /// This is the MERGED list — the Prelude's surviving declarations first,
    /// then the user's. Use [`main_decls`](Self::main_decls) for the source
    /// module's own top-level declarations.
    ///
    /// Named `ast`, not `program`: the value IS the AST node (`Module`), at
    /// whatever stage the pipeline has brought it to — desugared by inference,
    /// then REPLACED by the reducer's output (`crate::compile` reassigns this
    /// field). "Program" names a module plus a runner, which this is not.
    pub ast: Module,
    /// The module these declarations belong to — the START of every name chain
    /// lowering resolves.
    pub module: ModuleId,
    /// `module Main`'s own top-level declarations, before the Prelude is merged
    /// in.
    ///
    /// Haskell 2010 §5.1: a source file with NO module header IS `module Main
    /// where`. Measured on GHC 9.10.3 — the interface file it produces says
    /// `interface Main`, and its `exports:` section is EMPTY: `Main` is the
    /// program's entry, so it exports nothing, and its `main :: IO t` is the
    /// only thing a runner looks for. That is the whole module system rill
    /// needs today: the user's file is `Main`, and lowering emits one value
    /// track per declaration THIS list holds, so a runner picks what it needs
    /// (`main` for a program, a probe for an expression).
    ///
    /// The Prelude is excluded on purpose: its definitions are library code that
    /// inlines at its uses, and emitting all 36 of them would multiply the IR to
    /// serve names nothing selects.
    pub main_decls: Vec<crate::ast::Decl>,
    /// Resolved type schemes of every top-level definition, keyed by name.
    /// The entry definition's scheme (`decl_schemes[entry]`) replaces the old
    /// `process_ty`: lowering reads the entry's resolved type from here.
    pub decl_schemes: HashMap<String, Scheme>,
    // NO `cafs` FIELD. CAF-ness is a property of a DECLARATION, answered by the
    // module that declares it (`TypeEnv::is_caf`), not a flat name set. Measured
    // why the set could not work: it was `{n | scheme.lam_count == 0}` over the
    // whole visible environment, so it always held the Prelude's `otherwise` and
    // `__prelude_end`, and one `String` key could not tell them from a program's
    // names. The old doc also said "zero signal input channels" — a concept this
    // language does not have (measured: no `in_channels` anywhere).
    /// The compile-time type environment (aliases, newtypes, data types),
    /// built once here and shared with lowering.
    pub type_env: TypeEnv,
    /// The evaluation mode this program was compiled under (the file pragma,
    /// or the API-supplied mode when the file carries none).
    pub mode: Mode,
    /// The dictionary the type checker SELECTED at every class-method call
    /// position, keyed by the call's source span: `(class, evidence)`.
    ///
    /// This is design §3.0's third consequence — inference proves the
    /// constraint and RECORDS the instance choice, so lowering inserts the
    /// dictionary the type checker chose instead of re-deriving it from
    /// signatures.
    ///
    /// The evidence is one of:
    ///
    /// - a **concrete type** (`Int`, `Tuple2 Int Int`) — the call site solved the
    ///   class variable and that instance's dictionary is the argument;
    /// - **`ValueTy::Dict(g)`** — the call sits inside a class-constrained
    ///   body, so the class variable is ABSTRACT and the witness is the GIVEN
    ///   constraint's incoming dictionary for class `g` (the enclosing
    ///   `C g`). `g` differs from the method's own class only through a
    ///   superclass projection (`Ord a`'s dictionary carries `Eq a`'s), which
    ///   is exactly the slot lowering projects.
    ///
    /// A position with no entry has no dictionary argument (for example a
    /// primitive-kernel call selected outside a given context still records
    /// its concrete type; only positions inference never reached are absent).
    /// Prelude bodies are typed in a SEPARATE context whose spans index the
    /// prelude text, so their selections are deliberately NOT merged here — a
    /// span from that text would not name a position in the user's source.
    ///
    /// ONE RECORD PER SELECTION, in the order inference made them. The SPAN is
    /// part of the VALUE, never the identity: the same span can carry several
    /// selections and several instantiations of one selection.
    ///
    /// * One span, two SELECTIONS: in `0 == (x + 0)` the outer `==` and the
    ///   inner `+` are the same desugared operator token. Keyed by span alone,
    ///   the inner one overwrote the outer and lowering fell back to its own
    ///   coarse static type for the literal selector — a silent wrong `Bool`.
    /// * One span, two INSTANTIATIONS: a generated instance body
    ///   (`instance Eq a => Eq [a]`) is ONE AST shared by every instantiation,
    ///   so its recursive `==` is typed once per element type — `Eq [Double]`,
    ///   `Eq [[Double]]`, … — all at the SAME span. Any map keyed by the span
    ///   can keep only the last of them, and the dictionary plan then lacks one
    ///   of the levels GHC builds with `$fEqList ($fEqList $fEqInteger)`.
    ///
    /// A list of records makes both cases unrepresentable: nothing can collide,
    /// and a reader selects by whatever it actually knows (`span`, `class`, and
    /// — where it has one — the type).
    pub dict_selections: Vec<DictSelection>,
    /// The value type inference gave each LITERAL, keyed by its source span
    /// (`start`, `end`).
    ///
    /// A numeric literal is `fromInteger (n :: Integer)` / `fromRational (r ::
    /// Rational)` (Haskell 2010 §6.4.1), so the type it lowers at is the one its
    /// class variable finally took — by unification with the context, by
    /// instance selection, or by defaulting. Inference decides that ONCE, in its
    /// three stages; this map is that decision, so lowering converts to it
    /// instead of re-deriving a representation from the position.
    pub literal_tys: HashMap<(usize, usize), ValueTy>,
    /// The type each literal was DECIDED to have at its own span, recorded when
    /// unification settled its class variable (see `record_literal_instance`).
    /// Lowering reads it to convert the exact payload to the right type.
    pub literal_instances: HashMap<(usize, usize), ValueTy>,
    /// The constraints STILL OPEN when inference finished, as
    /// `(class, variable, span)`.
    ///
    /// Section 4.3.4's defaulting runs at the end of inference and answers for
    /// everything it CAN default. What it cannot default (no numeric class, a
    /// user class, an empty candidate intersection) is exactly what LOWERING
    /// must not invent an answer for: `lower.rs`'s result-directed branch used
    /// to substitute `Integer` unconditionally, which is a numeric default
    /// applied to `Monad` — a class with no such instance.
    ///
    /// Recorded here so lowering consumes the checker's rule instead of
    /// keeping a second, weaker implementation of it.
    pub open_constraints: Vec<(String, TypeVarId, Span)>,
}

/// Inference context: fresh var supply, definition schemes, local bindings,
/// and a signature source for built-in resolution.
pub(crate) struct Ctx {
    /// The next free type-variable id. A `Cell` rather than a plain field: a
    /// `fresh` closure is handed to helpers while the caller also borrows
    /// other `Ctx` fields immutably, so allocating an id must not need
    /// `&mut Ctx`. Before this, such call sites cloned the whole `TypeEnv`
    /// (measured: ~174 µs per clone) only to satisfy the borrow checker.
    next: std::cell::Cell<TypeVarId>,
    /// The regions the `runST` calls of the FINAL pass are running, as
    /// `(call span, region)`.
    ///
    subst: Subst,
    decls: HashMap<String, Scheme>,
    /// Names that came from an already-compiled MODULE (the schemes seeded by
    /// [`Ctx::for_module`]), not from the module being typed.
    ///
    /// A PRELUDE definition and a user definition may share a name — GHC reports
    /// `Ambiguous occurrence` at the USE rather than refusing the declaration —
    /// so the placeholder pass must not treat a seeded name as a duplicate of
    /// the one the user is about to declare.
    imported_names: HashSet<String>,
    locals: HashMap<String, ArrowTy>,
    /// The compile-time type environment (aliases, newtypes, data types).
    ///
    /// Holds EVERY module's tables. A symbol query must NOT read it directly:
    /// the flat tables are keyed by SPELLING and shared, so a user `data Tuple2`
    /// overwrites the `Compiler` module's entry and the already-typed prelude
    /// bodies then project the user's fields (measured: `no field 'first' in
    /// 'Tuple2'` at a PRELUDE span). Queries go through [`Self::data_of`] and
    /// friends, which start at [`Self::module`] and descend the import chain.
    /// The compile-time environment, SHARED rather than owned.
    ///
    /// A `Ctx` only ever READS it (every query resolves, unifies or looks a
    /// name up; nothing mutates it), so a request for one method body in the
    /// middle of lowering must not copy six symbol tables. `Rc` makes entering
    /// a context a reference-count bump, which is what lets lowering ASK for a
    /// body's typing instead of looking one up in a snapshot.
    env: std::rc::Rc<TypeEnv>,
    /// The module this context types — the FIRST component of every qualified
    /// name it resolves.
    ///
    /// Not ambient state: a context types exactly one module, and the id is
    /// fixed at construction by whoever began that module. It is the `<module>`
    /// in `<module>.<name>`, which is the entity identity (Haskell 2010
    /// §5.5.2), so it is what makes `Compiler.Tuple2` and `Main.Tuple2` two names
    /// rather than one.
    module: ModuleId,
    /// Recursion guard for typeclass method inlining: resolved
    /// (class, type, method) calls currently on the expansion path.
    method_lifting: HashSet<(String, String, String)>,
    /// Recursion guard for INSTANCE-BODY TYPING (see
    /// `infer_instance_method_bodies`).
    ///
    /// Separate from `method_lifting` because `runST` CLEARS that one around a
    /// lambda body ("a lambda body is a deferred computation"), and an instance
    /// body that performs a region (`hold x = runST (let act = ... in act)`)
    /// then loses the guard that stops the walk re-entering the SAME body --
    /// measured as a compiler stack overflow, 3010 entries deep.
    instance_typing: HashSet<(String, String, String)>,
    /// Head-argument bindings of a constraint instance (`instance (Monad m) =>
    /// Arrow (Kleisli m)`): head arg name → concrete type taken from the
    /// call-site concrete container's LEADING args (`Kleisli Maybe Double Double`
    /// → `m := Maybe`). The constraints discharge against these, and the
    /// instance body's own record construction unifies against the same
    /// concrete type via the expected-type threading.
    /// Head-argument bindings of constraint instances, as a LEXICAL STACK.
    ///
    /// One frame per instance body currently being typed. A frame is pushed on
    /// entry and popped on exit, and a LOOKUP walks from the innermost frame
    /// outward, exactly like a variable captured from an enclosing scope.
    ///
    /// A flat map cannot express this. MEASURED with one map: 108 lookups, of
    /// which **34 are served by a binding written at a SHALLOWER nesting level**
    /// (`CROSS ('Kleisli','m') written@0 read@1`, `written@1 read@2`,
    /// `written@2 read@3`) — an outer instance's binding is a legitimate part of
    /// an inner body's scope. The other 74 read their own frame. The same
    /// measurement shows the flat map also OVERWRITES: `Show (Tuple2 a b)`,
    /// `Eq (Tuple2 a b)`, `Ix (Tuple2 a b)` and `Monad (ST s)` all use the bare
    /// head-variable names `"a"`, `"b"`, `"s"`, so a nested inlining destroyed
    /// its own bindings (`WRITE ctor=ST head_arg=s := Var(223)` with the map
    /// still holding `{"s": Var(197)}`).
    ///
    /// A stack gives both properties for free: inner frames shadow outer ones
    /// (so the `Tuple2` / `ST` names stop colliding) while the outer frames stay
    /// REACHABLE (so the 34 cross-scope reads keep working), and no call site
    /// has to remember to save and restore anything.
    type_var_bindings: Vec<HashMap<String, ValueTy>>,
    /// Names of SIGNATURE-LESS CURRIED definitions (`at a i = a ! i`, whose
    /// body is a λ-nest). Such a decl is typed as a VALUE (its λ-chain), so its
    /// scheme carries the structured parameter shapes the body recovered
    /// (`Array i e` from the constrained `(!)`) — shapes the user never
    /// wrote. A call-site mismatch then dumps those recovered shapes as if
    /// they were the user's own source. The M10 diagnostic consults this set
    /// to point at the missing annotation instead.
    retry_inferred_decls: HashSet<String>,
    /// The evaluation mode (strict/complete). Complete mode's value-track
    /// retry re-registers a recursive decl's scheme with value-rate channels
    /// (§: recursion is the lazy value track).
    mode: Mode,
    /// Span (`start`, `end`) of every `runST` / `runSTArray` application whose
    /// body is a real `ST s a` computation → the region's result type (`a` for
    /// `runST`, the frozen `Array i e` for `runSTArray`). Lowering has no
    /// unification substitution, so this is the only record of the result
    /// type: the `ST` record's own lowered type carries no argument (its `a`
    /// lives only inside the `unST` field type).
    /// The SCOPE STACK: one entry per enclosing `let`/`where` group.
    ///
    /// A nested group's bindings SHADOW the enclosing scope instead of colliding
    /// with it (Haskell 2010 §3.17), and they must be gone when the group ends.
    /// Keeping that fact in a STACK is what makes it structural: an entry is
    /// pushed on entry and popped on exit, so a forgotten `pop` is a missing
    /// statement rather than a table that silently keeps a stale name.
    ///
    /// Before this, six tables were saved and restored BY HAND at four call
    /// sites (`saved_decls`, `saved_bodies`, `saved_locals`, `saved_sig_defs`, …
    /// with a `.clone()` each), and each site had to remember the whole set. A
    /// site that forgot one leaked a binding outward — measured: the Prelude's
    /// `Monad IO` body binds `let p = …`, which made a user's top-level `p` a
    /// `duplicate definition`.
    ///
    /// The tables a scope OWNS are exactly the ones a nested group may rebind:
    /// value schemes, lambda parameters, definition bodies, and signature-ness.
    /// Everything else (`imported_names`, `method_lifting`, `given`, the
    /// substitution) is either module-global or explicitly scoped by its own
    /// save/restore for a different reason.
    scopes: Vec<Scope>,
    /// How many NESTED definition groups (`let`/`where`) enclose the expression
    /// being inferred. A nested group's bodies see the enclosing λ-parameters,
    /// so `infer_decl_body` keeps `ctx.locals` instead of clearing it.
    nested_group_depth: usize,
    /// The class constraints GIVEN to the body currently being inferred, in
    /// declaration order. Inside `mk :: Ix i => …` this holds one `Ix`/`i`
    /// witness, and a method call of `Ix` resolves against that GIVEN witness
    /// instead of demanding a concrete call-site type (design §3.0: the body is
    /// typed ONCE, under the abstract dictionary).
    ///
    /// Empty outside a constrained body. Saved and restored around every body
    /// inference, exactly like `locals`.
    given: Vec<GivenVar>,
    /// True while inferring a body whose context is NOT a definition signature:
    /// an INSTANCE method body (its context is the instance head) or the
    /// compiler-owned PRELUDE. The §4.1.3 signature-context check does not apply
    /// to either — the prelude's own signatures are validated when it is loaded
    /// (`TypeEnv::register_prelude`), and an instance's bodies are typed under
    /// the instance's context.
    in_instance_body: bool,
    /// The DEFINITION whose body is being typed, innermost last.
    ///
    /// A demand raised inside a body (`(!)`'s `Ix` in `at a i = a ! i`) has no
    /// reference to name, so a diagnostic that wants to say WHERE the ambiguity
    /// came from can only say "inside `at`". GHC says it the same way:
    /// ``Ambiguous type variable 'i0' arising from a use of 'at'``.
    ///
    /// A stack, not a slot: an instance body is typed inside a declaration's
    /// body, and the innermost name is the one the user wrote.
    current_def: Vec<String>,
    /// The SCOPES an instance's CONTEXT is discharged in, innermost last.
    ///
    /// Haskell 2010 §4.3.2 makes instance selection GLOBAL: a call uses the one
    /// instance that matches its type, and the module that DECLARES it need not
    /// be importable from where the BODY was written. The body's free NAMES are
    /// scoped to its writer (§5.5.2) — that rule is a name lookup and is
    /// untouched — but its context is not a name: `Ix (Tuple2 a b)` is written
    /// in `Data.Ix` under `(Ix a, Ix b)`, and once a call site binds `a := Idx`
    /// the constraint is `Ix Idx`, about the CALLER's type, declared in the
    /// caller's module. Measured: such a body reported
    /// "no instance of `Ix` for type `Idx`" while the instance was declared in
    /// the program and perfectly visible there.
    ///
    /// So the context is asked of a SCOPE rather than of one module's import
    /// graph. Empty means "the module being typed", which is every ordinary
    /// call site and is what keeps §5.5.2's visibility rule intact. Typing a body
    /// the checker already SELECTED pushes that selection's scopes — the
    /// body's own module and the call site's — and a nested request inherits
    /// them, which is what makes a recursive instance body resolvable.
    ctx_scopes: Vec<ModuleId>,
    /// True while inferring the body of a definition that DECLARES a `::`
    /// signature. Only such a body has a context the §4.1.3 check can violate;
    /// an unsigned binding's context is INFERRED (GHC: `f (Just x) | x > 2.0 =
    /// …` compiles with `Ord a` inferred).
    in_signed_body: bool,
    /// The dictionary the type checker selected at each method call position,
    /// keyed by the call's span and the class whose method is called (see
    /// [`TypedModule::dict_selections`]).
    dict_selections: Vec<DictSelection>,
    /// The class constraints inference has not discharged yet — **stage 2's
    /// backlog**, spent when the enclosing binding group closes.
    ///
    /// Every numeric literal contributes one (`Num a` for `fromInteger`,
    /// `Fractional a` for `fromRational`: Haskell 2010 §6.4.1), and so does a
    /// method call whose class variable nothing has solved yet. Each entry names
    /// the class, the type variable its class variable resolved to, and the use
    /// site.
    ///
    /// Its two consumers are the stages this module separates explicitly:
    ///
    /// * **stage 2 (discharge)** — a variable unification has since made
    ///   CONCRETE must have an instance, and a missing one is reported as
    ///   `no instance of \`C\` for type \`T\`` (never as a unification failure:
    ///   unification is what made it concrete, so it succeeded);
    /// * **stage 3 (default)** — a variable STILL unresolved at a binding's
    ///   close, not fixed by the group's own types and carrying only standard
    ///   numeric classes, takes `default (Integer, Double)`.
    residual: Vec<Residual>,
    /// The type variable each numeric literal's `fromInteger`/`fromRational`
    /// produced, keyed by the literal's source span.
    ///
    /// A span is inferred many times in one program — a selector operand is
    /// typed by the dispatcher and again by the application rule, and a body is
    /// inferred twice per definition group — so the LAST write is the
    /// authoritative one: it is the variable the final substitution carries and
    /// the one stages 2 and 3 spend. Recording the VARIABLE (not a type) is what
    /// lets the three stages answer after the fact; [`literal_types`] is only
    /// consulted once they have run.
    literal_vars: HashMap<(usize, usize), TypeVarId>,
    /// The type each literal's class variable was DECIDED to have, keyed by the
    /// literal's source span. [`literal_vars`] names the variable; this names
    /// the answer once a stage or a unification settled it.
    literal_instances: HashMap<(usize, usize), ValueTy>,
    /// The RESOLVED value type of every expression, keyed by its span — Task
    /// 10's single channel from inference to lowering. Written by
    /// `infer_expr_expected`; read by nothing yet (adoptive phase).
    value_tys: HashMap<(usize, usize), ValueTy>,
    /// Whether inference is in a definition group's FINAL pass.
    ///
    /// [`infer_decl_group_inner`] types every body twice — first with placeholder
    /// schemes (to recover each definition's shape), then again with the real
    /// schemes (so signal port counts are right). Only the second pass's type
    /// variables are the ones the finished program carries, and only it can see
    /// the schemes of the definitions it calls. Literal typing is therefore
    /// recorded ONLY in that pass; see [`Ctx::literal_vars`].
    final_pass: bool,
    /// Residuals whose class variable is still open when a TOP-LEVEL group
    /// closes. Stage 3 runs on them once, after every group is typed.
    deferred_defaults: Vec<Residual>,
    /// Demands whose class variable is still open when the body is typed.
    ///
    /// `(!) :: Ix i => …` binds `i` to the call's shape immediately, but the
    /// SHAPE's components are solved later (by unification with the arguments,
    /// then §4.3.4's defaulting). Recording the demand at the use would freeze
    /// `Ix (Tuple2 Var Var)` — a type no instance can be keyed by — and
    /// discarding it would lose the demand; measured, the second left the
    /// program with no `Ix` dictionary at all. So the demand is kept and
    /// resolved where the substitution is FINAL.
    deferred_demands: Vec<(Span, String, ValueTy)>,
    /// Whether §4.3.4's DEFAULTING may run at all in this context.
    ///
    /// A dictionary-typed body — an INSTANCE method (§4.3.2) — is checked under
    /// its head's substitution, where the class variable is abstract BY
    /// CONSTRUCTION: `instance (Eq a, Eq b) => Eq (Tuple2 a b)` has no type for
    /// `a`, and none is wanted. Defaulting would replace that abstract variable
    /// with `Integer`, which is exactly the premature commit the Report leaves
    /// to the CALL SITE: §4.3.4 is about an expression whose OWN type has an
    /// ambiguous variable, not about a body that is polymorphic by design.
    default_allowed: bool,
}

/// ONE enclosing `let`/`where` group's binding tables.
///
/// A group's bindings shadow the enclosing scope (Haskell 2010 §3.17) and must
/// not outlive it. [`Ctx::scopes`] holds these; [`Ctx::push_scope`] and
/// [`Ctx::pop_scope`] are the ONLY writers, so a group cannot be entered without
/// an exit.
///
/// The fields are exactly the tables a nested group may rebind:
///
/// * `decls` — the value schemes (`let f = …` binds a scheme, and the scheme
///   carries the body `func_target` resolves a first-class value through, so
///   the two cannot disagree);
/// * `locals` — λ-parameters and pattern bindings (`let (a, b) = …`).
///
/// A table NOT listed here is not a scope question: `imported_names` is the
/// module's (an import cannot be shadowed by a `let`), `method_lifting` is the
/// expansion stack's, and the substitution belongs to the whole inference.
///
/// Two tables, not six: `sig_decls` was DEAD (written, never read — measured: 0
/// reads), and `decl_bodies` said the same thing as the scheme's own body, so
/// it was folded into [`Scheme::body`].
#[derive(Debug, Clone, Default)]
struct Scope {
    /// The names this group DECLARES, with the schemes it gave them.
    ///
    /// Only these are scoped — not the whole table. A group's BODY adds
    /// λ-parameters and pattern bindings to `locals` as it is typed, and a
    /// restore that reinstated a whole-table snapshot erased them: measured,
    /// `(||) False y = y` reported `unknown identifier 'y'` (and `$arg1`) because
    /// entering the group's scope lost the parameter its own body had bound.
    ///
    /// Keeping the DECLARED names is what a scope actually owns, and it answers
    /// the duplicate question too: a name the ENCLOSING scope already has is a
    /// legal SHADOW (Haskell 2010 §3.17), while two declarations of one name in
    /// the SAME group are an error.
    declared: Vec<(String, Option<Scheme>)>,
}

/// One undischarged class constraint (see [`Ctx::residual`]).
#[derive(Debug, Clone)]
struct Residual {
    /// The class whose dictionary the constraint demands.
    class: String,
    /// The type variable its class variable resolved to.
    var: TypeVarId,
    /// The use site, for the diagnostic.
    span: Span,
    /// Whether the constraint was demanded by a NUMERIC LITERAL.
    ///
    /// A literal is not a dictionary USE. Haskell 2010 §6.4.1 gives it the
    /// meaning `fromInteger (n :: Integer)` / `fromRational (r :: Rational)`,
    /// and both payloads are exact and class-free: the digits the source wrote
    /// need no `Num`, `Fractional`, `Eq` or `Ord` — the ratio's numerator and
    /// denominator are `Integer` by `Ratio`'s own declaration. The class
    /// variable of such a constraint therefore decides only WHICH instance the
    /// CONVERSION targets, and lowering reads that from
    /// `TypedModule::literal_tys` (the kernel payload) — never from the
    /// dictionary table. So the constraint must still be CHECKED (a literal
    /// unified with `List b` is `Fractional (List Integer)`: no instance, an
    /// error), but it must not create a table entry, or `main = 1.0` would
    /// claim four dictionaries that nothing reads.
    literal: bool,
    /// The DEFINITION this demand came from, when the demand entered through a
    /// bare reference to a class-constrained binding (`g = at`).
    ///
    /// A reference INSTANTIATES the referent's scheme, so the residual's
    /// variable is a fresh copy that appears in no `ctx.decls` entry — measured
    /// for `g = at`: the reference made `Var(13)` while `at`'s scheme holds
    /// `Var(8)`. Without this field a diagnostic can neither find the scheme nor
    /// name the definition, and prints a lone `a` that says nothing about the
    /// variable's POSITION. GHC prints the shape instead:
    /// ``Relevant bindings include g :: Array i0 e -> i0 -> e``.
    from: Option<String>,
}

impl Ctx {
    /// Push one frame of head-argument bindings for an instance body.
    fn push_head_bindings(&mut self) {
        self.type_var_bindings.push(HashMap::new());
    }

    /// Pop the innermost frame, discarding every binding it made.
    fn pop_head_bindings(&mut self) {
        // The ROOT frame always exists, so a pop can never empty the stack.
        if self.type_var_bindings.len() > 1 {
            self.type_var_bindings.pop();
        }
    }

    /// Record `name := ty` in the INNERMOST frame.
    fn bind_head_arg(&mut self, name: String, ty: ValueTy) {
        if let Some(frame) = self.type_var_bindings.last_mut() {
            frame.insert(name, ty);
        }
    }

    /// The binding of `name`, searched from the innermost frame outward.
    ///
    /// Lexical, not global: an inner instance body sees its own frame first and
    /// an enclosing body's bindings after that, which is what the 34 measured
    /// cross-scope lookups need.
    fn head_arg(&self, name: &str) -> Option<&ValueTy> {
        self.type_var_bindings
            .iter()
            .rev()
            .find_map(|frame| frame.get(name))
    }

    // THE NAME ACCESSORS. Every symbol query goes through one of these, and
    // each starts at `self.module` and descends the import chain. A flat shape
    // table bypasses ownership and lets one module's `data Tuple2` answer another
    // module's question — measured as `no field 'first' in 'Tuple2'` at a PRELUDE
    // span, which is why no such table exists.
    //
    // `resolve` reports `Ambiguous` when two DISTINCT modules declare the name
    // (Haskell 2010 §5.5.2). A shape query folds that to `None`: "what is X's
    // shape" has no answer when X is ambiguous, and the ambiguity itself is
    // diagnosed where X is USED.

    /// THIS module, as the unit a name query is asked in.
    ///
    /// The ONE way a name query should be written: `ctx.m().data_of(name)`
    /// instead of `ctx.env.data_of(name, ctx.module)`. The pair cannot be
    /// split, so no call site can pass an id that disagrees with the
    /// environment it reads.
    pub(crate) fn m(&self) -> crate::types::ty::Module<'_> {
        crate::types::ty::Module::new(&self.env, self.module)
    }

    /// The declared DATA shape of `name`, as visible from this module.
    pub(crate) fn data_of(&self, name: &str) -> Option<&DataInfo> {
        self.env.data_of(name, self.module)
    }

    /// Whether `name` is itself a declared TYPE (not a constructor of one).
    pub(crate) fn is_declared_type(&self, name: &str) -> bool {
        self.env.is_declared_type(name, self.module)
    }

    /// The declared CLASS of `name`, as visible from this module.
    pub(crate) fn class_of(&self, name: &str) -> Option<&super::ty::ClassInfo> {
        self.env.class_of(name, self.module)
    }

    /// A context for compiling ONE module.
    ///
    /// Every fresh-per-module field is reset here and every accumulated field is
    /// seeded from `schemes` — the schemes of the modules already compiled. That
    /// split is what makes a module's `subst`, `locals` and `residual` safe to
    /// DROP once the module is done: its schemes are quantified (measured: no
    /// unquantified vars across all 36 Prelude schemes), so nothing in them
    /// points back into the substitution that produced them.
    ///
    /// The id counter is NOT part of the reset: `next` keeps counting across
    /// modules so a `TypeVarId` is unique program-wide. Resetting it per module
    /// would make two modules agree on `Var(3)` for unrelated variables, which
    /// today only works because schemes are quantified — an invariant this
    /// constructor must not rely on.
    pub(crate) fn for_module(
        env: std::rc::Rc<TypeEnv>,
        module: ModuleId,
        mode: Mode,
        schemes: &[(String, Scheme, Option<Expr>)],
        next: TypeVarId,
    ) -> Ctx {
        let mut ctx = Ctx {
            next: std::cell::Cell::new(next),
            subst: Subst::default(),
            decls: HashMap::new(),
            imported_names: HashSet::new(),
            locals: HashMap::new(),
            env,
            module,
            method_lifting: HashSet::new(),
            instance_typing: HashSet::new(),
            type_var_bindings: vec![HashMap::new()],
            retry_inferred_decls: HashSet::new(),
            mode,
            nested_group_depth: 0,
            given: Vec::new(),
            in_instance_body: false,
            current_def: Vec::new(),
            ctx_scopes: Vec::new(),
            in_signed_body: false,
            dict_selections: Vec::new(),
            residual: Vec::new(),
            literal_vars: HashMap::new(),
            literal_instances: HashMap::new(),
            value_tys: HashMap::new(),
            final_pass: false,
            deferred_defaults: Vec::new(),
            deferred_demands: Vec::new(),
            default_allowed: true,
            scopes: Vec::new(),
        };
        for (name, scheme, body) in schemes {
            // The body lives IN the scheme, so seeding and querying cannot
            // disagree about which body belongs to which name.
            let mut scheme = scheme.clone();
            if scheme.body.is_none() {
                scheme.body = body.clone();
            }
            ctx.decls.insert(name.clone(), scheme);
            ctx.imported_names.insert(name.clone());
        }
        ctx
    }

    /// Enter a NESTED binding group (`let`/`where`).
    ///
    /// Pushes the four tables a group may rebind: the value schemes (a `let`
    /// binds schemes, and a scheme carries its own body) and the locals
    /// (λ-parameters, pattern bindings). Whatever the group declares shadows the
    /// enclosing scope for as long as it is open, which is what Haskell 2010
    /// §3.17 specifies and what a `Vec` makes structural: an entry is pushed on
    /// entry and popped on exit, so an unbalanced scope is a missing statement
    /// rather than a table that silently keeps a stale name.
    fn push_scope(&mut self) {
        self.scopes.push(Scope {
            declared: Vec::new(),
        });
        self.nested_group_depth += 1;
    }

    /// Leave the innermost nested binding group, restoring the enclosing scope.
    fn pop_scope(&mut self) {
        if let Some(scope) = self.scopes.pop() {
            // Undo exactly what the group declared. A name it SHADOWED goes back
            // to the outer scheme; a name that is new disappears. Nothing else in
            // `decls` or `locals` is touched, so a body that bound its own
            // λ-parameters keeps them.
            for (name, outer) in scope.declared.into_iter().rev() {
                match outer {
                    Some(scheme) => {
                        self.decls.insert(name, scheme);
                    }
                    None => {
                        self.decls.remove(&name);
                    }
                }
            }
            self.nested_group_depth = self.nested_group_depth.saturating_sub(1);
        }
    }

    /// Everything this module contributes to the ones after it: its typed
    /// schemes, their bodies, and the id counter.
    ///
    /// This is the DROP POINT. A module's `subst`, `locals` and `residual` are
    /// meaningless to the next module and are left behind here — safe because a
    /// scheme is quantified (measured: no unquantified vars across all 36
    /// Prelude schemes), so nothing in it points into the substitution.
    pub(crate) fn into_module_out(self) -> crate::types::tcx::ModuleOut {
        // THE MODULE'S OWN LITERALS. Read before `decls` is moved.
        let literal_tys = literal_types(&self);
        let mut schemes: Vec<(String, Scheme, Option<Expr>)> = Vec::new();
        for (name, scheme) in self.decls {
            let body = scheme.body.clone();
            schemes.push((name, scheme, body));
        }
        // NO `dict_selections` HERE. A dictionary choice is state of the
        // INFERENCE stage that produced it, not a result the module publishes:
        // its only reader is lowering, in the same compilation, and a selection
        // that outlives its stage is a table keyed by a SPAN that no longer
        // names the text it came from. See `TypedModule::dict_selections`.
        // THE MODULE'S OWN LITERALS, resolved through the substitution that is
        // final at this point. A literal belongs to the module whose text holds
        // its span, so the module publishes the ones it typed — a caller that
        // inlines this module's body must not restate them.
        crate::types::tcx::ModuleOut {
            schemes,
            next: self.next.get(),
            value_tys: self.value_tys,
            literal_tys,
        }
    }

    /// Allocate a fresh, unbound type-variable id (shared by the scalar and
    /// value sides — both live in the same id space).
    fn fresh_id(&mut self) -> TypeVarId {
        self.bump()
    }

    /// Allocate an id through a shared borrow: the counter is a `Cell`.
    fn bump(&self) -> TypeVarId {
        let v = self.next.get();
        self.next.set(v + 1);
        v
    }

    /// Roll a PROBE back, keeping every variable id the probe's RESULT still
    /// mentions from being handed out again.
    ///
    /// A probe types an operand to learn its static type, then throws the
    /// typing away (`ctx.subst`, `ctx.residual`). Restoring the id COUNTER alone
    /// is wrong: the probe's result — `at`, `vty` — is KEPT and used as
    /// evidence, so the ids inside it are LIVE. Restoring the counter made the
    /// next `fresh_id()` re-issue one of them, and two different types then
    /// shared a variable.
    ///
    /// MEASURED, and it is the whole `f x = x < (1, 2)` failure: the probe typed
    /// the tuple literal, giving its components ids that `ctx.next` was then
    /// rewound past; `class_var_solved_ty` next allocated the class variable as
    /// `Var(1)` — the SAME id the tuple's first component had just been given —
    /// so the pattern `a` and the selector `Tuple2 a b` literally shared a
    /// variable, and the occurs-check reported `recursive function type: type
    /// variable 1 cannot unify with Con(Tuple2, [Var(1), Var(2)])` while GHC
    /// 9.10.3 answers `True` for the same program.
    ///
    /// Advancing past the live ids is the honest repair: those ids really are
    /// taken, and a fresh variable must mean a NEW variable (Haskell 2010
    /// §4.3.4's instantiation rule).
    fn rollback_probe(
        &mut self,
        subst: Subst,
        next: TypeVarId,
        residual: usize,
        kept: &[&ValueTy],
    ) {
        self.subst = subst;
        self.residual.truncate(residual);
        let mut floor = next;
        for t in kept {
            for v in value_free_vars(t, &self.subst) {
                floor = floor.max(v + 1);
            }
        }
        self.next.set(floor);
    }

    /// Type `e` SPECULATIVELY and report its type, then discard the typing.
    ///
    /// The answer is READ BEFORE the rollback, and that order is the whole
    /// point: typing an expression usually yields a VARIABLE and records its
    /// solution in the substitution, so `numerator (2 * (1 :: Integer) % 4)`
    /// returns `Var(28)` and it is the substitution that says `Var(28) =
    /// Integer`. Restoring the substitution first and resolving second asks
    /// about a variable nobody has solved any more.
    ///
    /// MEASURED as the reason `show (numerator (2 * (1 :: Integer) % 4))`
    /// recorded no `Show` selection at all: the probe answered `Integer`, the
    /// rollback erased it, the dispatch saw `Var(28)`, found no instance and
    /// DEFERRED the call — so lowering had no dictionary to read and had to
    /// guess. `show (1 :: Integer)` was unaffected because a concrete type
    /// comes back as itself, with no substitution entry to lose.
    ///
    /// `Err` means the probe learned nothing; the caller decides what that
    /// means, which is why this does not swallow the error.
    fn probe_expr_ty(&mut self, e: &Expr, what: &str) -> Result<ValueTy, CompileError> {
        let subst_mark = self.subst.clone();
        let next_mark = self.next.get();
        let residual_mark = self.residual.len();
        let t = infer_method_value_vty(self, e, what);
        // READ FIRST — the answer lives in the substitution the probe just built.
        let solved = t.as_ref().ok().map(|t| self.subst.resolve_value(t));
        let kept: &[&ValueTy] = match &solved {
            Some(t) => &[t],
            None => &[],
        };
        self.rollback_probe(subst_mark, next_mark, residual_mark, kept);
        match (t, solved) {
            (Ok(_), Some(solved)) => Ok(self.subst.resolve_value(&solved)),
            (Err(e), _) => Err(e),
            (Ok(_), None) => unreachable!("a successful probe has a resolved type"),
        }
    }

    fn fresh_vty(&mut self) -> ValueTy {
        ValueTy::Var(self.fresh_id())
    }

    /// [`Self::instantiate`] plus the instantiated class context.
    fn instantiate_with_constraints(&mut self, scheme: &Scheme) -> (ArrowTy, SchemeContext) {
        let mut vremap: HashMap<TypeVarId, TypeVarId> = HashMap::new();
        for v in &scheme.vars {
            // A fresh id for the value side: a generalized value-type variable
            // becomes a new unbound var at every instantiation site (rank-N
            // value polymorphism).
            let vf = self.fresh_id();
            vremap.insert(*v, vf);
        }
        let block = |b: &Block| value_instantiate(b, &vremap);
        // A constraint's variable is quantified by the scheme (Task 2's
        // invariant), so it is in `vremap`. A constraint whose variable the
        // scheme does not quantify is already concrete and needs no dictionary;
        // it keeps its id so the pairing stays visible rather than being
        // silently dropped.
        let constraints: SchemeContext = scheme
            .constraints
            .iter()
            .map(|(class, var)| (class.clone(), vremap.get(var).copied().unwrap_or(*var)))
            .collect();
        (
            ArrowTy {
                vty: block(&scheme.ty.vty),
            },
            constraints,
        )
    }

    fn free_vars(&self, t: &ArrowTy) -> Vec<TypeVarId> {
        let mut acc = Vec::new();
        // Value channels generalize their free value-type variables, so a
        // polymorphic value function (`id2 = fn x -> x`) is instantiated fresh
        // at every call site.
        for v in value_free_vars(&t.vty, &self.subst) {
            if !acc.contains(&v) {
                acc.push(v);
            }
        }
        acc
    }
}

/// Standard HM let-generalization: the quantified variables of a `let`/`where`
/// definition are the body's free variables MINUS those free in the enclosing
/// environment (lambda/match parameters). Generalizing over environment-free
/// variables is unsound: `let u = k.unKleisli in u x` inside `\k -> …` would
/// re-instantiate `u`'s type at each use with FRESH `m a b`, severing the link
/// between the parameter's container (`k : Kleisli m a b`) and the result
/// (`u x : m b`) — so a result-directed method chain (`apply (compose (arr f)
/// (arr g)) 3.0`) never learns its monad. A top-level decl (empty environment)
/// still generalizes fully and stays polymorphic at every call site.
fn free_vars_quantified(ctx: &Ctx, t: &ArrowTy) -> Vec<TypeVarId> {
    let all = ctx.free_vars(t);
    let mut env: Vec<TypeVarId> = Vec::new();
    for (_, at) in ctx.locals.iter() {
        for v in value_free_vars(&at.vty, &ctx.subst) {
            if !env.contains(&v) {
                env.push(v);
            }
        }
    }
    all.into_iter().filter(|v| !env.contains(v)).collect()
}

/// A class constraint GIVEN to the body currently being inferred (design §3.0:
/// `mk :: Ix i => …` types its body once, with `Ix i` GIVEN rather than solved).
///
/// The witness is the abstract class variable. A method call whose class
/// variable is witnessed by this constraint is typed against the incoming
/// dictionary instead of demanding a concrete instance.
#[derive(Debug, Clone)]
struct GivenVar {
    /// The class the constraint names (`Ix`, `Ord`, `Monad`).
    class: String,
    /// The class variable's name, as the definition's signature spells it.
    name: String,
    /// The type this given witnesses.
    ///
    /// A given is NOT reducible to a type-variable id. Haskell 2010 §4.3.2's
    /// instance context is a constraint over the head's OWN parameters, and for
    /// `instance (Ix a, Ix b) => Ix (Tuple2 a b)` that means `Ix a` and `Ix b`
    /// where `a`/`b` are CONCRETE COMPONENT types once the container is known
    /// (`Tuple2 V4 V5`), not bare variables. Keeping only an id discarded
    /// exactly those, and the body then re-selected its own instance with the
    /// whole container substituted for the class variable — each level adding
    /// one more level of nesting, which never terminates.
    ///
    /// MEASURED on GHC 9.10.3 (`-ddump-simpl`, -XHaskell2010): the body of
    /// `instance (Ix a, Ix b) => Ix (a, b)` is `\ @a @b $dIx1 $dIx2 …` and its
    /// recursive calls apply THOSE dictionaries —
    /// `($dIx1 `cast` …) (lo1, hi1) i1`. The component types travel as the
    /// dictionaries' own parameters; nothing is re-substituted.
    ty: ValueTy,
    /// The variable id, when the given IS a bare variable (a definition's
    /// signature constraint or a constructor class). `None` for a decomposed
    /// instance context, whose witness is a concrete component type.
    id: Option<TypeVarId>,
}

impl GivenVar {
    /// Whether `t` is this given witness — the evidence that a method call's
    /// class variable IS this constraint rather than an unrelated unsolved
    /// variable.
    ///
    /// An arity-0 class (`Ix i`) is witnessed by the variable occurring
    /// ANYWHERE in the type (`Tuple2 i i` for `rangeSize`, bare `a` for `==`). A
    /// constructor class (`Functor f`) is witnessed by a type whose head is the
    /// class variable (`f a`), which the signature conversion spells with the
    /// variable's name.
    fn witness_of(&self, env: &TypeEnv, t: &ValueTy) -> bool {
        // A decomposed instance context witnesses a CONCRETE component type
        // (`Ix a` with `a := Tuple2 V4 V5`), and there is no id to look for: the
        // question is whether the call site's type IS that component. Unifying is
        // the honest test, and it is decisive where an id search cannot be.
        if self.id.is_none()
            && !matches!(self.ty, ValueTy::Con(_, _, _) if self.ty_is_bare_name(env))
        {
            let mut probe = Subst::default();
            return unify_value(env, &self.ty, t, &mut probe, Span::new(0, 0)).is_ok();
        }
        match self.id {
            // The class variable is witnessed by a type it IS — never by a type
            // it merely OCCURS INSIDE.
            //
            // `Ord a` licenses `a`'s comparison, not `(a, b)`'s: the tuple needs
            // `Ord a` AND `Ord b`, and answering otherwise selected `Ord`'s
            // `(<)` DEFAULT for the whole tuple at a call site where only a
            // component was witnessed. The default then inlined `compare x y`
            // with `x := Tuple2 a b` while the context still said `Ord a`, and
            // unification reported `recursive function type: type variable 7
            // cannot unify with Con(Tuple2, [Var(7), Var(8)])`.
            //
            // MEASURED before this rule: `(1.0, 2.0) < (1.0, 3.0)` was refused
            // that way while GHC 9.10.3 answers `True`, and so was every
            // `Eq (Array i e)` (the Report compares `assocs`, a list of PAIRS).
            //
            // A CONSTRUCTOR variable (`Monad m`, `Functor f`) is the one shape
            // whose occurrence is at a type's HEAD: `f a` is `TyConApp(f, [a])`,
            // and the given really does describe that application's head. The
            // kind decides which reading applies, and `TyConApp`'s first field
            // is exactly where a higher-kinded variable lands.
            Some(id) => match t {
                ValueTy::Var(v) | ValueTy::TyConVar(v) => *v == id,
                ValueTy::TyConApp(f, _) => *f == id,
                _ => false,
            },
            // A variable the signature never recorded has no id to match, so
            // fall back to the NAME the signature spells.
            None => matches!(
                t,
                ValueTy::Con(n, _, _) if n.is(env, &self.name)
            ),
        }
    }

    /// Whether this given's type is just the bare NAME the signature spells (a
    /// constructor class `Functor f`), rather than a concrete component type.
    fn ty_is_bare_name(&self, env: &TypeEnv) -> bool {
        matches!(&self.ty, ValueTy::Con(n, _, args) if args.is_empty() && n.is(env, &self.name))
    }

    /// The type this given stands for, in the spelling the signature conversion
    /// gives the class variable.
    ///
    /// A bare variable given answers `Var(id)`: `ClassVarSubst::Ty` then splices
    /// its own arguments, so `m a` becomes `TyConApp(m, [a])` and unifies with
    /// `Maybe Double` by binding `m := Maybe`.
    ///
    /// A decomposed instance context answers the COMPONENT type it was built
    /// from. That is the whole point of keeping `ty`: `rangeSize ((lo1, hi1))`
    /// inside `instance (Ix a, Ix b) => Ix (Tuple2 a b)` must be typed at the
    /// component (`Tuple2 V4 V5`), which is also what makes the call a GIVEN one
    /// instead of a fresh instance selection.
    fn abstract_ty(&self, env: &TypeEnv) -> ValueTy {
        match self.id {
            Some(id) => ValueTy::Var(id),
            None if self.ty_is_bare_name(env) => ValueTy::Con(
                env.intern(&self.name),
                env.builtin_owner(&self.name),
                Vec::new(),
            ),
            None => self.ty.clone(),
        }
    }
}

/// The class context of a scheme INSTANTIATED at one use site: `(class, its
/// freshened type variable)`.
///
/// [`Ctx::instantiate_with_constraints`] produces this alongside the
/// instantiated type, so a caller learns which constraints the particular use
/// must discharge.
type SchemeContext = Vec<(String, TypeVarId)>;

/// The GIVEN constraint that witnesses a method call of class `class` against
/// `evidence`.
///
/// A class's constraint is witnessed by a given of that class OR of any class
/// that ENTAILS it (System FC: the superclass dictionary is a field of the
/// subclass one), so inside `Ord a =>` a call to `Eq`'s `(==)` resolves against
/// the `Ord` witness. The recorded evidence is the GIVEN class, which is the
/// dictionary that actually arrives — projecting the superclass slot is
/// lowering's job, not a second lookup here.
///
/// `None` when no given witnesses `evidence`: the call is then an ordinary
/// call-site dispatch (or an error, if no concrete type solved it either).
fn given_witness<'a>(
    given: &'a [GivenVar],
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    evidence: &ValueTy,
) -> Option<&'a GivenVar> {
    given
        .iter()
        .find(|g| env.entails(&g.class, class, from) && g.witness_of(env, evidence))
}

/// The GIVEN constraint (if any) that types a method call, decided by the same
/// selector the concrete dispatcher uses: the expected RESULT type for a
/// result-directed method, otherwise the class-var argument's static type.
///
/// This is the "resolve against the GIVEN constraint" half of design §3.0. It
/// returns a witness only when the call's selector IS one of the body's
/// constraints, so a concrete call inside a constrained body (`List`'s `length`
/// on a list, an `Ix Int` call on a literal bounds pair) still dispatches on its
/// own concrete type.
fn given_for_method_call(
    ctx: &mut Ctx,
    class_name: &str,
    class_var: &str,
    sig: &crate::ast::TypeExpr,
    args: &[Expr],
    expected: Option<&ValueTy>,
    span: Span,
) -> Result<Option<GivenVar>, CompileError> {
    if ctx.given.is_empty() {
        return Ok(None);
    }
    let result_directed = matches!(
        sig,
        crate::ast::TypeExpr::TFunc(targs, _)
            if !targs.is_empty() && targs.iter().all(|a| !type_expr_mentions(a, class_var))
    );
    if result_directed {
        let Some(exp) = expected else {
            return Ok(None);
        };
        let exp = ctx.subst.resolve_value(exp);
        return Ok(given_witness(&ctx.given, &ctx.env, ctx.module, class_name, &exp).cloned());
    }
    let arity = ctx.class_of(class_name).map(|c| c.arity).unwrap_or(0);
    let selector_idx = if arity == 0 {
        class_var_selector_index(sig, class_var, args.len(), |i| {
            is_bare_nullary_method_ref(ctx, &args[i], class_name)
        })
    } else {
        ctx.env.class_var_arg_index(sig, class_var)
    };
    let Some(idx) = selector_idx.filter(|i| *i < args.len()) else {
        return Ok(None);
    };
    // The operand is typed as a PROBE, exactly as `try_dispatch` does: the only
    // question asked here is "is this operand witnessed by one of the body's
    // givens?", and the OPERATIVE typing happens in the ordinary dispatch this
    // function either short-circuits or falls through to.
    //
    // Two things follow, and both were wrong before.
    //
    // 1. A probe failure is NOT a verdict. An operand that cannot be typed with
    //    no expected type can be perfectly typeable once the method's parameter
    //    supplies the expectation: `second`'s container argument is
    //    `arr (\x -> x + 1.0)`, a result-directed method call that needs the
    //    container's `Kleisli m …` (`arr` alone reports "the expected type is not
    //    concrete"). Letting that error escape through `?` ABORTED the ordinary
    //    dispatch that would have supplied the expectation — measured on
    //    `apply (second (arr (\x -> x + 1.0))) ((3.0, 4.0))`, which GHC 9.10.3
    //    accepts and rill refused with "cannot resolve method `compose` of
    //    `Arrow`".
    // 2. The probe's effects must be rolled back. Left behind, the operand is
    //    typed twice, each typing instantiating its scheme at a FRESH variable,
    //    and only one of the two is the one under the method's class variable.
    let Some(at) = ctx.probe_expr_ty(&args[idx], "argument").ok() else {
        // No verdict from the probe: the ordinary dispatch decides, and it is
        // the one that can report a real failure.
        return Ok(None);
    };
    let witness = given_witness(&ctx.given, &ctx.env, ctx.module, class_name, &at).cloned();
    if witness.is_none() {
        // No witness for this class. If the operand is ABSTRACT the body is
        // using a method its signature's context never granted — the §4.1.3
        // restriction, reported rather than silently dispatched (OD-54).
        require_context_witness(ctx, class_name, &at, span)?;
    }
    Ok(witness)
}

/// Whether a call of a name that is BOTH a class method and a class-constrained
/// definition routes to the METHOD because the body's GIVEN constraint witnesses
/// its class variable.
///
/// No PRELUDE name is dual any more: `!` is the array accessor and `index` the
/// pure `Ix` offset method, so each has one role and nothing has to guess. The
/// routing remains the general rule for any user definition that shadows a
/// method name with a constrained definition.
///
/// The test is the method's own class-var PATTERN (`Tuple2 i i` for `Ix`), not
/// mere mention: a signature whose class variable also appears in a container
/// argument (`C i => Array i e -> i -> e`) must not have that argument's type
/// read as the class variable, or the pattern would match a shape the method
/// does not accept.
fn given_routes_to_method(ctx: &Ctx, name: &str, selector_ty: &ValueTy) -> bool {
    if ctx.given.is_empty() {
        return false;
    }
    let Some(class_name) = ctx.env.class_of_method(name, ctx.module) else {
        return false;
    };
    let Some(info) = ctx.class_of(&class_name) else {
        return false;
    };
    let class_var = info.var.clone();
    let Some(sig) = info
        .methods
        .iter()
        .find(|(m, _)| m == name)
        .map(|(_, s)| s.clone())
    else {
        return false;
    };
    // The method's class-var parameter PATTERN with the given variable in the
    // class-var position (`Tuple2 i i` for `Ix.index`). A method with no such
    // pattern (`mempty: m`) has nothing to match, so a dual name cannot occur.
    let Some(arg_idx) = crate::types::ty::class_var_param_pattern(&sig, &class_var) else {
        return false;
    };
    let inner = match &sig {
        crate::ast::TypeExpr::TConstrained(_, inner) | crate::ast::TypeExpr::TForall(_, inner) => {
            inner.as_ref()
        }
        other => other,
    };
    let arg_te = match inner {
        crate::ast::TypeExpr::TFunc(targs, _) => targs.get(arg_idx),
        _ => None,
    };
    let Some(arg_te) = arg_te else {
        return false;
    };
    for g in &ctx.given {
        if !ctx.env.entails(&g.class, &class_name, ctx.module) {
            continue;
        }
        // A DECOMPOSED instance context (`instance (Ix a, Ix b) => Ix (Tuple2 a
        // b)`) witnesses a CONCRETE component type, so it has no variable id —
        // the component itself is the evidence, matched by unifying it with the
        // selector. Skipping it here left such a body re-selecting its own
        // instance, which never terminates.
        let Some(id) = g.id else {
            let mut probe = Subst::default();
            if unify_value(&ctx.env, &g.ty, selector_ty, &mut probe, Span::new(0, 0)).is_ok() {
                return true;
            }
            continue;
        };
        let mut next = 0u32;
        let pattern = crate::types::infer::class_var_pattern_vty(
            &ctx.env,
            ctx.module,
            &class_var,
            id,
            arg_te,
            &mut || {
                next += 1;
                ValueTy::Var(next)
            },
        );
        let mut probe = Subst::default();
        if unify_value(&ctx.env, &pattern, selector_ty, &mut probe, Span::new(0, 0)).is_err() {
            continue;
        }
        // An ABSTRACT match leaves the given variable unbound; a match that
        // SOLVED it to a concrete type is an ordinary concrete dispatch (the
        // body happens to call the method at one instantiation) and must not be
        // reported as a given route.
        if matches!(probe.resolve_value(&ValueTy::Var(id)), ValueTy::Var(_)) {
            return true;
        }
    }
    false
}

/// Type a class-method call under a GIVEN constraint: the method's type is its
/// class signature with the class variable kept ABSTRACT (the given's own
/// variable), never a concrete instance.
///
/// This is the `Ix i =>` judgement applied to one call: `inRange b ix` inside
/// `checkedOffset :: Ix i => …` has type `Tuple2 i i -> i -> Bool` for the SAME
/// abstract `i` the enclosing body was annotated with, so the call composes with
/// the body's parameters. Nothing is selected: the dictionary is the caller's.
///
/// The class variable is spelled the way the definition's own signature
/// conversion spells it, so the call's type meets the body's types:
///
/// - arity-0 (`Ix i`): the bare variable id (`Tuple2 i i` → `Tuple2 Var(i) Var(i)`);
/// - constructor class (`Functor f`): the abstract application head, which the
///   signature conversion spells as the class variable's NAME (`f a` →
///   `App("f", [a])`), so keeping the name keeps the two in step.
fn infer_method_under_given(
    ctx: &mut Ctx,
    class_var: &str,
    given: &GivenVar,
    sig: &crate::ast::TypeExpr,
    args: &[Expr],
    span: Span,
) -> Result<ArrowTy, CompileError> {
    let cv_subst = ClassVarSubst::Ty(given.abstract_ty(&ctx.env));
    let (param_tys, ret) = signature_param_and_result_tys_conv(
        &ctx.env,
        ctx.module,
        class_var,
        &cv_subst,
        sig,
        || ValueTy::Var(ctx.bump()),
    );
    let ret = ret.unwrap_or_else(|| ctx.fresh_vty());
    apply_args_curried(ctx, &param_tys, &ret, args, span, "method")
}

/// THE application rule's ARITY judgement, split out so a caller can reject a
/// surplus argument before doing its own signature conversion — the order each
/// site's diagnostics had before the rule was shared.
fn check_application_arity(
    expected: usize,
    got: usize,
    span: Span,
    what: &str,
) -> Result<(), CompileError> {
    if got > expected {
        // The DIAGNOSTIC is a TYPE mismatch, because that is what the surplus
        // argument actually is. Measured on GHC 9.10.3, for a function:
        //
        //     f x y = x + y;  f 1.0 2.0 3.0
        //     • No instance for `Num (t0 -> Double)`
        //       (maybe you haven't applied a function to enough arguments?)
        //
        // and for a constructor (`J :: a -> T a`):
        //
        //     J 1 2
        //     • Couldn't match expected type: `t0 -> T Int`
        //                   with actual type: `T a1`
        //     • The function `J` is applied to two visible arguments,
        //       but its type `a -> T a` has only one
        //
        // Neither is an arity verdict: arity > 1 is SUGAR for a curried nest,
        // so the extra argument meets the RESULT, and the wrong number of
        // arguments is a wrong TYPE. The count stays in the message as the
        // concrete help GHC also gives, but the reason is the mismatch.
        return Err(CompileError::Type {
            msg: format!(
                "{what} expects {expected} argument(s), got {got}: the surplus \
                 argument meets the result type, which is not a function"
            ),
            span,
        });
    }
    Ok(())
}

/// THE application rule: apply a function type — `params` and `ret`, already
/// converted from a signature — to a call's `args`.
///
/// Haskell 2010 §4.3.3: a function type is curried, so an application's first
/// judgement is its arity. Fewer arguments than `params` is a PARTIAL
/// application and yields the curried remainder (`a -> b -> r` applied to one
/// argument is `b -> r`); exactly `params.len()` is a FULL application and
/// yields `ret` — never the whole arrow; more arguments than parameters is a
/// compile error naming the arity.
///
/// This is the application half of every SIGNATURE-driven call site in this
/// module: the primitive-method paths, the source-instance dispatch, a method
/// or constructor used as a first-class value, the builtin signature catalog,
/// the runtime closure application, and a constrained definition's call.
/// `what` is the subject the arity diagnostic names (`"expression"`,
/// ``"`f`"``, ``"method `fromInteger` of `Num`"``, ``"constructor `Just`"``),
/// which is what keeps each site's existing wording byte-identical.
///
/// Callers keep their own signature conversion and substitution work: the
/// parameters and result arrive already converted, and only the application
/// half is shared.
///
/// Two families stay outside it, because their arity is not a signature's:
/// user definitions and closure values count λ-parameters (`check_def_call_args`
/// / `applied_result`), and the collection catalog carries its own
/// per-operation arities.
///
/// The result type is returned RESOLVED through the substitution, so a caller
/// that pinned the result to an expected type (`pin_result_to_expected`, or a
/// signature whose variables the arguments just solved) sees the concrete type
/// it will produce, not the variable that stood for it.
fn apply_args_curried(
    ctx: &mut Ctx,
    params: &[ValueTy],
    ret: &ValueTy,
    args: &[Expr],
    span: Span,
    what: &str,
) -> Result<ArrowTy, CompileError> {
    // ARITY IS NOT A SEPARATE JUDGEMENT. Haskell 2010 §4.3.3 makes application
    // curried, so `(f a b) c` is "apply `f a b`, then apply the result to `c`" —
    // an over-application is an ordinary mismatch at the RESULT, not an arity
    // verdict. GHC measures it that way (9.10.3, `-fno-code`):
    //
    //     f a b = a;  g :: Double; g = f 1.0 2.0 3.0
    //     • No instance for 'Fractional (t0 -> Double)'
    //       arising from the literal '1.0'
    //       (maybe you haven't applied a function to enough arguments?)
    //
    // So the surplus is applied to the return type below, where unifying it
    // with a non-function produces the same diagnostic GHC does.
    //
    // Every supplied argument is unified against its parameter, so the call
    // site — not the result — solves the signature's type variables.
    //
    // A parameter typed `Buffer` also accepts a signal computation
    // (`fp i1` where `fp : Buffer -> Buffer` and `i1` is the program's Buffer
    // input) as well as a Buffer value, so that one case is checked through the
    // expression's own type instead of being re-inferred at the parameter type.
    //
    // The bare inference is ATTEMPTED, never propagated: a result-directed
    // argument with no argument of its own to solve the class variable (`zero`,
    // `mempty` — `sine 440.0 0.5 0.0 + zero`) only types under the expected
    // type the parameter supplies, so a failed bare inference must fall through
    // to the expected-type path instead of aborting the application.
    for (a, pt) in args.iter().zip(params.iter()) {
        if ctx.subst.resolve_value(pt).is_buffer(&ctx.env) {
            if let Ok(at) = infer_expr(ctx, a) {
                if at.arity_out() == 1 && at.vty.is_buffer(&ctx.env) {
                    unify_value(&ctx.env, &at.vty, pt, &mut ctx.subst, a.span())?;
                    continue;
                }
            }
        }
        // A `Forall` parameter is checked by the expected-type hook (which
        // skolemizes the forall, gives its constraints, and checks the
        // argument against the body). Its resulting type is the argument's own
        // `Forall` (or, for an expression whose type unified to the body, the
        // skolemized form); check it against the parameter.
        let resolved_pt = ctx.subst.resolve_value(pt);
        if matches!(resolved_pt, ValueTy::Forall(_)) {
            // The expected-type hook skolemizes the forall, gives its
            // constraints, checks the argument under the body and runs the
            // residual-entailment check — that IS the subsumption check. The
            // returned type is the argument's original `Forall`; compare the
            // two polytypes structurally (alpha-equivalence) so a mismatch in
            // the body is still reported.
            let at =
                infer_method_value_vty_expected(ctx, a, "argument", Some(resolved_pt.clone()))?;
            unify_value(&ctx.env, &at, &resolved_pt, &mut ctx.subst, a.span())?;
            if let Expr::NumericLit(..) = a {
                record_literal_instance(ctx, a.span());
            }
            continue;
        }
        let at = infer_method_value_vty_expected(ctx, a, "argument", Some(pt.clone()))?;
        // A LITERAL argument's class variable is its `fromInteger` /
        // `fromRational` target, and this unification just decided it. Record
        // the decision AT ITS OWN SPAN so lowering converts the exact payload to
        // the type the enclosing expression needed — not to a default it would
        // otherwise pick. Haskell 2010 folds the conversion into a constant at
        // compile time (`x :: Double; x = 1` is `D# 1.0##`); rill keeps the
        // exact payload and converts at run time, so the TARGET is the thing it
        // must remember, and the argument's parameter type is exactly that.
        if let Expr::NumericLit(..) = a {
            record_literal_instance(ctx, a.span());
        }
        // An ordinary application: the argument must inhabit the parameter,
        // exactly. In particular a numeric literal does NOT widen into a
        // `Buffer` parameter — `FixedBuffer Double` has no `Num`/`Fractional`
        // instance, so `bufferMul b 0.5` is the type error GHC reports; the
        // conversion has a name of its own (`bufferFromDouble 0.5`). The
        // argument's own type is the LEFT operand so the diagnostic reads
        // "cannot unify value type Double with Int" — the mismatch's subject
        // first, as every routed site reported it.
        // An ACTUAL `Forall` passed to a non-forall parameter is instantiated
        // at the use before the check (`id` / a polymorphic local where a
        // monomorphic function is expected).
        let at_resolved = ctx.subst.resolve_value(&at);
        let at = match at_resolved {
            ValueTy::Forall(p) => instantiate_forall(ctx, &p, a.span()),
            other => other,
        };
        unify_value(&ctx.env, &at, pt, &mut ctx.subst, a.span())?;
    }
    // A partial application keeps the remaining parameters as a function value
    // (Haskell 2010 §4.3.3); a full application yields the result. Both are
    // resolved through the substitution, so the caller sees the concrete call
    // type rather than the variables the arguments just solved.
    let ret = ctx.subst.resolve_value(ret);
    // `min` keeps the slice in range when the call supplies MORE arguments than
    // the signature declares: those are the surplus applied to the result below,
    // so the parameter list is exhausted rather than indexed out of bounds.
    let consumed = args.len().min(params.len());
    let rest: Vec<ValueTy> = params[consumed..]
        .iter()
        .map(|t| ctx.subst.resolve_value(t))
        .collect();
    let applied = if rest.is_empty() {
        ArrowTy::value_channel(ret)
    } else {
        ArrowTy::value(nest_thunk(&rest, ret))
    };
    // SURPLUS arguments apply to the RESULT (`f a b c` = `(f a b) c`). One
    // application per extra argument, against whatever the result type is: a
    // non-function result is the mismatch GHC reports.
    let mut cur = applied;
    for _ in consumed..args.len() {
        let cur_vty = ctx.subst.resolve_value(&cur.vty);
        let (cur_params, cur_ret) = match &cur_vty {
            ValueTy::Thunk(..) => {
                let (flat, ret) = crate::types::ty::flatten_thunk(&cur_vty);
                (flat, ret.clone())
            }
            other => (Vec::new(), other.clone()),
        };
        if cur_params.is_empty() {
            // Applying a value that is not a function is a type error at the
            // application: this is the honest reading of the source, and the
            // message is the one the enclosing position expects.
            return Err(CompileError::Type {
                msg: format!(
                    "`{what}` is applied to more arguments than its type takes: `{}` is not a function",
                    ctx.env.type_spelling(&cur_vty)
                ),
                span,
            });
        }
        cur = ArrowTy::value_channel(cur_ret);
    }
    Ok(cur)
}

/// Whether a dispatch's evidence is only the selector's HEAD CONSTRUCTOR name —
/// the `method_dispatch_key` fallback — rather than a solved class variable.
///
/// The fallback exists so a structurally DERIVED instance (`Eq Array`, keyed by
/// the head `Array`) answers every `Array i e`. For a class whose instances are
/// keyed by the FULL type (`Ix`, keyed by `Tuple2 Int Int`) the same fallback
/// names a type no instance exists for, and the class variable is the unsolved
/// thing the caller must still default.
fn cv_subst_is_head_only(cv: &ClassVarSubst, head: &str) -> bool {
    matches!(cv, ClassVarSubst::Ctor(c, _) if c == head)
}

/// The concrete type a dispatch selected, for [`record_selection`]. A
/// constructor-class dispatch (`ClassVarSubst::Ctor`) names the constructor
/// only — its head arguments come from the call site and are not part of the
/// selection — so it is recorded as the bare application.
fn selection_evidence(env: &TypeEnv, cv: &ClassVarSubst) -> ValueTy {
    match cv {
        ClassVarSubst::Ty(t) => t.clone(),
        // The applied form, so the evidence describes the whole type:
        // `Ctor("Kleisli", [Maybe])` is `Kleisli Maybe`, which is what a
        // constraint-parameterised instance is keyed against.
        ClassVarSubst::Ctor(c, lead) => {
            ValueTy::Con(env.intern(c), env.builtin_owner(c), lead.clone())
        }
        ClassVarSubst::Var(id) => ValueTy::Var(*id),
    }
}

/// Record the dictionary the type checker selected at a method call position.
///
/// The evidence is a concrete [`ValueTy`] when a call site solved the class
/// variable, and `ValueTy::Dict(g)` when the call sits under a GIVEN constraint
/// `C g` (the abstract-dictionary case). Under a given constraint the class
/// variable IS the given variable, so the incoming dictionary is the only
/// witness that exists — there is no concrete type to record yet.
///
/// Recording is keyed by the call's span AND the class whose method is called.
/// The span alone is not unique — an inner and an outer operator desugar to the
/// same token span (`0 == (x + 0)`), so keying on the span alone silently
/// dropped one of the two selections. Nothing is written for a position with no
/// witness: a call whose class variable neither the given context witnesses nor
/// a concrete type solves is a typing error before this point.
/// Record the type a LITERAL's class variable finally has, read at its own
/// span.
///
/// A literal is `fromInteger`/`fromRational` applied to an exact payload, so its
/// "instance" is decided like any other class variable — by unification from
/// every direction. When the position has just decided it, the answer is stored
/// here so lowering converts the payload to THAT type instead of re-deriving a
/// default from a coarser static type.
fn record_literal_instance(ctx: &mut Ctx, span: Span) {
    let Some(&id) = ctx.literal_vars.get(&(span.start, span.end)) else {
        return;
    };
    let solved = ctx.subst.resolve_value(&ValueTy::Var(id));
    if !matches!(
        solved,
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
    ) {
        ctx.literal_instances.insert((span.start, span.end), solved);
    }
}

/// Reject a class method used inside a signature whose CONTEXT does not supply
/// that class.
///
/// Haskell 2010 §4.1.3: a type signature's context restricts the body. Inside
/// `f :: a -> a -> Bool; f x y = x < y` there is no `Ord a` witness, so GHC
/// reports `No instance for Ord a` and tells the author to add the context.
/// rill resolved `(<)` against whatever instance the operand type named and
/// never compared the result with the declared context, so the context was
/// documentation rather than a restriction — which also hid every consequence
/// of the `Num`/`Ord` split (OD-52/OD-54).
///
/// A call is legal when either:
/// - the declared context (or a superclass of it) witnesses the class, or
/// - the operand's static type names a CONCRETE instance, so the call is a
///   call-site dispatch the body is entitled to make (`length` on a real list,
///   `(+)` on `Double` inside a `Num a =>` body, `Eq Int` under `Ord a`).
///
/// Only an ABSTRACT operand with no matching witness is rejected — exactly the
/// case GHC reports.
fn require_context_witness(
    ctx: &Ctx,
    class_name: &str,
    evidence: &ValueTy,
    span: Span,
) -> Result<(), CompileError> {
    // A CONCRETE evidence type needs no CONTEXT witness — but it does need an
    // INSTANCE, and only a SIGNED, non-instance body is asked here (an unsigned
    // body's types are still being inferred). Skipping the instance question
    // outright is what let `g :: Double -> Double -> Double; g x y = quot x y`
    // compile: the operand is concrete, so no context was consulted and nobody
    // asked whether `Integral Double` exists. GHC rejects that source with
    // `No instance for Integral Double`. The context answers "is the class
    // GRANTED here"; the registry answers "is the class TRUE of this type".
    if !matches!(
        evidence,
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
    ) {
        if !ctx.in_signed_body || ctx.in_instance_body {
            return Ok(());
        }
        // An instance is keyed EITHER by the constructor HEAD (`Eq Array`, a
        // structurally derived marker) OR by the FULL applied type
        // (`Num (FixedBuffer Double)`, `Ix (Tuple2 Int Int)`). Both spellings are
        // legitimate, so the registry is asked for both — rejecting on one
        // failed lookup would report a missing instance for a type that has one.
        let head = ctx.env.type_name_of_vty(evidence);
        let full = crate::types::ty::value_type_key(&ctx.env, evidence);
        let registered = [head.clone(), full.clone()]
            .into_iter()
            .flatten()
            .any(|key| {
                ctx.env
                    .instance_of(class_name, key.as_str(), ctx.module)
                    .is_some()
            });
        if !registered {
            let shown = head.or(full);
            if let Some(key) = shown {
                return Err(CompileError::Type {
                    msg: format!("no instance of `{class_name}` for type `{key}`"),
                    span,
                });
            }
        }
        return Ok(());
    }
    // An OPEN variable is not evidence of anything: it is an operand whose type
    // a sibling or the signature has yet to fix (`0 == x` with `x :: Integer`
    // types the literal from `x`). Reporting here would reject programs GHC
    // accepts, so this check only judges what the signature has already made
    // abstract-but-known — the case where the variable IS one of the body's own
    // type variables.
    if !ctx
        .given
        .iter()
        .any(|g| matches!(evidence, ValueTy::Var(v) | ValueTy::TyConVar(v) | ValueTy::TyConApp(v, _) if g.id == Some(*v)))
        && !matches!(evidence, ValueTy::Var(v) | ValueTy::TyConVar(v) | ValueTy::TyConApp(v, _) if ctx.subst.rigid_name.contains_key(v))
    {
        return Ok(());
    }
    // The operand is abstract: the class must come from the declared context.
    // `given_witness` already looks through superclasses (`Ord a` witnesses
    // `Eq a`), so it is the one judgement to ask.
    if given_witness(&ctx.given, &ctx.env, ctx.module, class_name, evidence).is_some() {
        return Ok(());
    }
    // Inside an inlined INSTANCE body the class witness comes from the instance
    // head, not from a definition signature, so there is no declared context to
    // violate here.
    if ctx.in_instance_body {
        return Ok(());
    }
    // Only a definition that DECLARES a signature has a context to violate.
    // `f (Just x) | x > 2.0 = …` has no `::`, and GHC INFERS `Ord a` for it
    // (measured: that program compiles and runs), so an unsigned binding is
    // never this error.
    if !ctx.in_signed_body {
        return Ok(());
    }
    Err(CompileError::Type {
        msg: format!(
            "no witness for `{class_name}` in this signature's context: the body uses \
             `{class_name}` at the abstract type `{}`, which no declared constraint \
             supplies (add `{class_name}` to the context)",
            ctx.env.type_spelling(evidence)
        ),
        span,
    })
}

/// Resolve every demand this context is holding, in ITS CURRENT substitution.
///
/// Called where a group closes: that is the moment the group's variables are
/// solved, so a demand recorded while they were open becomes a selection. A
/// demand whose components still mention a variable after that names no
/// instance and is dropped — the same "no concrete type, no selection" rule
/// every dispatch arm follows.
fn resolve_deferred_demands(ctx: &mut Ctx) {
    let demands = std::mem::take(&mut ctx.deferred_demands);
    for (span, class, bound) in demands {
        let resolved = ctx.subst.resolve_value(&bound);
        if contains_unresolved(&resolved, &ctx.subst) {
            // NOT DISCARDED YET: a LATER group may still solve it, and the
            // demand was made by the module being compiled.
            ctx.deferred_demands.push((span, class, resolved));
            continue;
        }
        record_selection(ctx, span, &class, &resolved);
    }
}

fn record_selection(ctx: &mut Ctx, span: Span, class: &str, evidence: &ValueTy) {
    // UNRESOLVED evidence records nothing. A DEFERRED dispatch (see
    // `infer_ref_expected`) legitimately runs before any stage has fixed the
    // class variable; writing the still-variable type here would later read as
    // a selection at an unknown type. The residual is what carries the demand
    // until a stage answers it.
    if matches!(
        evidence,
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
    ) {
        return;
    }
    ctx.dict_selections.push(DictSelection {
        span,
        class: class.to_string(),
        evidence: evidence.clone(),
    });
}

///

/// The number of leading λs of a definition body.
///
/// The parser's currying pass clears a multi-parameter definition's parameter
/// list and wraps the body in nested lambdas (`take n xs = …` becomes
/// `take = \n -> \xs -> …`), so a definition's true λ-arity is its remaining
/// `params().len()` plus the body's leading λs.
///
/// Also consulted by lowering to align a recovered λ-parameter list with a
/// definition's λ-nest depth before specializing it per call site.
/// The number of leading unary arrows in a value type — the λ-count a scheme
/// for that type must carry (`a -> b -> c` is 2).
fn thunk_depth(ty: &ValueTy) -> usize {
    match ty {
        ValueTy::Thunk(_, r) => 1 + thunk_depth(r),
        _ => 0,
    }
}

pub(crate) fn leading_lambda_count(body: &Expr) -> usize {
    match body {
        Expr::Lambda { body, .. } => 1 + leading_lambda_count(body),
        _ => 0,
    }
}

/// Wrap a flat argument list into a curried nest: `([a, b], [r])` →
/// `Thunk([a], [Thunk([b], [r])])`.
///
/// The unary value model represents a multi-parameter function as a nest of
/// single-argument thunks, so a reconstructed signature must be nested: a flat
/// `Thunk([a, b], [r])` would not unify with an inferred lambda type
/// (`\a -> \b -> …` infers to the nest).
fn nest_thunk(arg_tys: &[ValueTy], ret_ty: ValueTy) -> ValueTy {
    let mut ty = ret_ty;
    for a in arg_tys.iter().rev() {
        ty = ValueTy::thunk(a.clone(), ty);
    }
    ty
}

/// Consume `n` application steps from a function type.
///
/// Haskell 2010 §4.3.3 applies ONE argument at a time, so this walks the type n
/// times:
///
/// * a `Thunk(a, r)` consumes the argument and continues at `r`;
/// * a `Var` instantiates at a fresh nest of the REMAINING arity (GHC's
///   `t0 := (t1 -> t2)`), which is what makes `f x = x; f (\y -> y) (\z -> z)`
///   legal — measured ACCEPTED on GHC 9.10.3;
/// * a CONCRETE non-function with arguments left is the mismatch, and `None`
///   lets the caller report it (`f x y = x + y; f 1.0 2.0 3.0` is "No instance
///   for Num (t0 -> Double)").
fn applied_result(ctx: &mut Ctx, vty: &ValueTy, n: usize) -> Option<ValueTy> {
    let mut cur = vty.clone();
    for step in 0..n {
        match crate::types::ty::flatten_thunk(&cur) {
            (_args, ValueTy::Var(_) | ValueTy::TyConVar(_)) => {
                // The result is not known yet: it becomes a fresh nest over the
                // arguments that are still to come.
                let remaining = n - step;
                let args: Vec<ValueTy> = (0..remaining).map(|_| ctx.fresh_vty()).collect();
                let ret = ctx.fresh_vty();
                let wanted = nest_thunk(&args, ret.clone());
                if unify_value(&ctx.env, &cur, &wanted, &mut ctx.subst, Span::new(0, 0)).is_err() {
                    return None;
                }
                return Some(ret);
            }
            (args, ret) => {
                if args.is_empty() {
                    // A concrete non-function with an argument still to apply.
                    return None;
                }
                if step + 1 == n {
                    let rest: Vec<ValueTy> = args[1..].iter().map(|a| (*a).clone()).collect();
                    return Some(if rest.is_empty() {
                        ret.clone()
                    } else {
                        nest_thunk(&rest, ret.clone())
                    });
                }
                cur = ValueTy::thunk(args[0].clone(), ret.clone());
            }
        }
    }
    Some(cur)
}

/// The sum TYPES that declare a constructor with the given name, each paired
/// with the MODULE that declares it.
///
/// The module is not decoration. A constructor's scheme is built from its OWN
/// sum's payload, so the lookup must name the DECLARING module: `data Maybe =
/// MyM Double` in a user module shadows nothing textually, but it puts a second
/// `Maybe` in the registry, and reading the prelude's payload for the user's
/// type (or the reverse) yields a scheme whose parameter count belongs to
/// neither. Measured: `data Maybe = MyM Double; p = Just 1.0` reported
/// "`constructor `Just`` is applied to more arguments than its type takes",
/// because the scheme was built from the USER's zero-payload `Maybe` while the
/// constructor came from the prelude's.
fn sum_types_with_ctor(ctx: &Ctx, ctor: &str) -> Vec<(String, crate::types::ty::ModuleId)> {
    // A CONSTRUCTOR MUST BE IN SCOPE, not merely part of a visible type's shape.
    //
    // §5.2 separates the two: exporting `T` alone names the type and hides its
    // constructors, and the Report's own example is exactly this module
    //
    //     module M (T) where  data T = A | B
    //
    // where `A` is `Data constructor not in scope` outside `M`. `prelude`
    // exports `Integer` without a `(..)`, so `IS`/`IP`/`IN` are hidden.
    //
    // Reading the SHAPE instead let them through: `data_of("Integer")` answers
    // the full `DataInfo` (a type's shape is its declaration), and this walk
    // accepted any constructor found there. MEASURED: `x = IS` COMPILED, while
    // `resolve("IS", Value)` said `Unknown` and `InferRefInner`'s last resort
    // would have said `unknown identifier`.
    //
    // `resolve` is the ONE authority for "is this name in scope" (§5.5.2), so it
    // decides here too. A constructor a module really does export still passes:
    // `Just` resolves from any module that imports `Prelude`.
    if !matches!(
        ctx.env
            .resolve(ctor, crate::types::ty::NameSpace::Con, ctx.module),
        crate::types::ty::Resolution::Declared(_) | crate::types::ty::Resolution::Ambiguous(_)
    ) {
        return Vec::new();
    }
    // ONLY THE DECLARATION THAT ACTUALLY DECLARES `ctor`.
    //
    // Several declarations may share a TYPE name (`data Tuple2` in a program and
    // the Prelude's own), which is legal — §5.5.2 reports the ambiguity at the
    // USE. A CONSTRUCTOR, though, belongs to exactly one of them, and this walk
    // already filters on `constructor(ctor).is_some()`; what it must NOT do is
    // let a same-named declaration that does not have the constructor be a
    // candidate. MEASURED: the Prelude's own `(>>=)` for `IO` matches
    // `(st, a)` — `(,)` of the Prelude's `Tuple2` — and with a user
    // `data Tuple2 = MyPair Double` in the program the pair's shape was read
    // from the user's declaration, failing the Prelude's own body with
    // `cannot unify value type Tuple2 with (State# World, a)`.
    ctx.env
        .data_entries_from_module(ctx.module)
        .into_iter()
        .filter_map(|(tname, info, module)| match info {
            info if info.constructor(ctor).is_some() => Some((tname, module)),
            _ => None,
        })
        .collect()
}

/// The payload value types of `ctor` within the sum type `sum_name`, looked up
/// by the SAME rule as every other type question: through the modules `from`
/// can see, recursively, and asking each declaration in turn.
///
/// `data_of(sum_name)` is the wrong question here. It answers with the
/// declaration the READER's scope selects, which for a shadowed name is a
/// DIFFERENT declaration than the one that owns the constructor: measured, with
/// `data Tuple2 = MyPair Double` in the program, the desugared `do` binds a pair
/// and asks for `(,)` — a constructor of the PRELUDE's `Tuple2` — while
/// `data_of("Tuple2")` answered the user's `MyPair`. A constructor and its sum
/// are one entity, so the lookup must find the declaration that HAS the
/// constructor, not the one whose name happens to match.
fn sum_ctor_payload(ctx: &Ctx, sum_name: &str, ctor: &str) -> Option<Vec<ValueTy>> {
    // THE DECLARATION THAT DECLARES `ctor`, among those named `sum_name`.
    //
    // Filtering on the NAME alone is not enough: several declarations may share
    // a type name, which is legal (§5.5.2 reports the ambiguity at the use), and
    // then the walk could return the shape of one that does NOT declare the
    // constructor — an empty payload. Filtering on `fields_of(ctor)` keeps only
    // the owner, which is what §5.5.2 makes a constructor's identity.
    ctx.env
        .data_entries_from_module(ctx.module)
        .into_iter()
        .filter(|(name, _, _)| name == sum_name)
        .find_map(|(_, info, _)| {
            info.fields_of(ctor)
                .map(|fields| fields.iter().map(|f| f.ty.clone()).collect())
        })
}

/// [`sum_ctor_payload`] for a constructor declared in `module`.
fn sum_ctor_payload_from(
    ctx: &Ctx,
    sum_name: &str,
    ctor: &str,
    module: crate::types::ty::ModuleId,
) -> Option<Vec<ValueTy>> {
    // FULLY QUALIFIED: `(module, sum_name)` names ONE declaration.
    //
    // `data_of(sum_name, module)` RE-RESOLVES the type name in that module's
    // scope, which is a different question and can answer a different entity.
    // MEASURED: with `data Maybe = MyM Double` in the program, the constructor's
    // owner is `(Maybe, 9)` and this was asked for `("Maybe", "MyM", 9)`;
    // `data_of` resolved `Maybe` in module 9's imports and answered the PRELUDE's
    // `Maybe` (`Nothing`, `Just`), where `MyM` does not exist — so the payload
    // came back empty and the scheme had zero parameters, reported as
    // "`constructor `MyM`` is applied to more arguments than its type takes".
    //
    // §5.5.2 makes `<module>.<name>` the entity identity, so the shape is read
    // from the declaration named, never through a scope walk.
    ctx.env
        .data_of_owned(sum_name, module)?
        .fields_of(ctor)
        .map(|fields| fields.iter().map(|f| f.ty.clone()).collect())
}

/// A sum constructor's CURRIED TYPE, the way Haskell 2010 §4.2.1 gives it:
/// `C :: t1 -> … -> tn -> T a1 … am`. Returned as the application rule's
/// `(params, ret)` pair.
///
/// - `params` are the constructor's PAYLOAD types, with the sum's type
///   parameters bound to those fresh immediately below;
/// - `ret` is the sum applied to FRESH type parameters (`Maybe a`, not the bare
///   `Maybe`), so a constructor used as a value keeps its result's type
///   parameter free.
///
/// A NULLARY constructor has empty `params` and is therefore a plain value
/// (`Nothing :: Maybe a`), by [`apply_args_curried`]'s own rule.
///
/// The sum's declared shapes carry PLACEHOLDER vars (`Var(1)`, `Var(2)` in the
/// builtin `Maybe`/`Either`, and the same ids for a declared `data Opt a`) that
/// are NOT live unification vars. Each is mapped to the positionally
/// corresponding fresh var of `ret`, which is what keeps the payload and the
/// result LINKED: `Cons 1.0 xs` is `t -> List t -> List t`, never two unrelated
/// types.
///
/// A placeholder BEYOND the sum's arity is a FREE type variable in a field of a
/// non-parameterized sum (`data T = C a`, where `a` is not bound by the
/// declaration — GHC rejects that declaration as a type error). Rill registers
/// it anyway, so it must not leak as a live unification variable: the
/// placeholder ids are small integers that ARE valid live ids, so leaving
/// `Var(1)` in place would make two independent uses (`x = C 1.0`, `y = C
/// "s"`) alias one variable and conflict. Each surplus placeholder gets a
/// FRESH var per instantiation instead, so the uses cannot alias.
fn sum_ctor_scheme_from(
    ctx: &mut Ctx,
    sum_name: &str,
    ctor: &str,
    module: crate::types::ty::ModuleId,
) -> (Vec<ValueTy>, ValueTy) {
    let payload = sum_ctor_payload_from(ctx, sum_name, ctor, module).unwrap_or_default();
    // THE ARITY OF THE DECLARATION THAT HAS THIS CONSTRUCTOR, never a
    // re-resolution of the type's SPELLING.
    //
    // `arity_of(sum_name, module)` asks `module`'s scope, which can answer a
    // different declaration of the same name. MEASURED, and it explains why one
    // constructor of 1500 broke: the arity feeds `(0..arity).map(fresh)`, so a
    // wrong 0 is INVISIBLE for every non-parameterised type (`Int`, `Double`,
    // `Char`, `Integer`, `Bool` — arity 0 either way) and only bites a
    // PARAMETERISED one, where 0 yields `Con(Tuple2, [])` instead of
    // `Con(Tuple2, [a, b])`. `Tuple2` is the only such type appearing in the
    // FIELD of `IO`/`ST`/`STM`, which is why only those paths saw it.
    let arity = ctx
        .env
        .ctor_sum_arity_at(ctor, module)
        .or_else(|| ctx.env.arity_of(sum_name, module))
        .unwrap_or(0);
    let result_args: Vec<ValueTy> = (0..arity).map(|_| ctx.fresh_vty()).collect();
    // One substitution list shared by every payload entry, so a placeholder
    // that appears twice in one constructor still means ONE type. Positions past
    // the sum's own parameters are filled with fresh live vars (see above).
    let mut subst_args = result_args.clone();
    let needed = payload.iter().map(max_placeholder).max().unwrap_or(0) as usize;
    while subst_args.len() < needed {
        subst_args.push(ctx.fresh_vty());
    }
    let params: Vec<ValueTy> = payload
        .iter()
        .map(|p| substitute_field_params(p, &subst_args))
        .collect();
    (
        params,
        ValueTy::Con(
            ctx.env.intern(sum_name),
            ctx.env.tycon_owner_in(sum_name, module),
            result_args,
        ),
    )
}

/// The largest placeholder index a declared field/payload type mentions (`1`
/// for `a`, `2` for `m b` in `data K m a b`), or `0` when it has none. Used to
/// size the substitution list for [`sum_ctor_scheme`].
fn max_placeholder(ty: &ValueTy) -> u32 {
    match ty {
        ValueTy::Var(k) | ValueTy::TyConVar(k) => *k,
        ValueTy::TyConApp(f, xs) => xs.iter().map(max_placeholder).fold(*f, |acc, x| acc.max(x)),
        ValueTy::Con(_, _, xs) => xs.iter().map(max_placeholder).max().unwrap_or(0),
        ValueTy::Thunk(arg, ret) => max_placeholder(arg).max(max_placeholder(ret)),
        _ => 0,
    }
}

/// Convert a data-declaration field/payload type expression into a value type,
/// substituting type-variable names with placeholder positions (`data Box a` →
/// field `value: a` becomes `Var(1)`, mirroring the builtin `Maybe`/`Tuple2`
/// shapes). Concrete type names resolve through [`TypeEnv::vty_of_name`].
///
/// A free lowercase name that no declaration shadows is a TYPE VARIABLE by
/// Haskell's lexical rules (§3.1), and becomes a placeholder variable — never a
/// nominal type. A buffer CHANNEL constructor is the buffer value type itself
/// (`FixedBuffer Double` → `Con("FixedBuffer", [Double])`). An undeclared UPPERCASE
/// name never reaches here — registration validation rejects it first.
///
/// Exposed for the category-prelude data registration (`Kleisli m a b` is
/// declared in the prelude and registered by [`TypeEnv::with_builtins`]).
pub(crate) fn data_field_vty(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    tyvars: &[String],
    te: &crate::ast::TypeExpr,
) -> ValueTy {
    let mut free: Vec<String> = Vec::new();
    data_field_vty_scoped(env, tyvars, te, &mut free, from)
}

/// [`data_field_vty`] with an explicit free-variable list.
///
/// A name that is neither a declared type nor one of the declaration's own type
/// parameters is a TYPE VARIABLE (Haskell 2010 §3.1), never a nominal type: the
/// nominal fallback that used to invent `Data(name, [])` here is what let an
/// unbound lowercase name pass as a phantom type. Free names are recorded in
/// `free` in first-appearance order so each keeps a stable placeholder id across
/// the fields of ONE declaration.
pub(crate) fn data_field_vty_with_free(
    env: &TypeEnv,
    tyvars: &[String],
    te: &crate::ast::TypeExpr,
    free: &mut Vec<String>,
) -> ValueTy {
    data_field_vty_scoped(env, tyvars, te, free, crate::types::ty::ModuleId::default())
}

/// [`data_field_vty_with_free`] resolving names in `owner`'s scope.
///
/// A `data` declaration's FIELD TYPES belong to the module that wrote them
/// (Haskell 2010 §5.5.2), so converting them in the reader's scope can pick a
/// different declaration of the same spelling. MEASURED, and it is the other
/// half of the `Tuple2` defect: this is where a field's `TApp("Tuple2", …)`
/// becomes a `ValueTy`, and an unscoped lookup made the Prelude's own
/// `Tuple2 (State# World) a` depend on whichever module was registering.
pub(crate) fn data_field_vty_scoped(
    env: &TypeEnv,
    tyvars: &[String],
    te: &crate::ast::TypeExpr,
    free: &mut Vec<String>,
    owner: crate::types::ty::ModuleId,
) -> ValueTy {
    data_field_vty_binders(env, tyvars, te, free, owner, &HashMap::new())
}

/// [`data_field_vty_scoped`] with the lexical overlay of enclosing `forall`
/// binders (name -> value-type id).
fn data_field_vty_binders(
    env: &TypeEnv,
    tyvars: &[String],
    te: &crate::ast::TypeExpr,
    free: &mut Vec<String>,
    owner: crate::types::ty::ModuleId,
    binders: &HashMap<String, ValueTy>,
) -> ValueTy {
    // A REAL SCOPE ALWAYS. The unscoped form never filled a parameterised
    // type's arguments — `Con(Tuple2, [])` — which is the measured defect.
    let resolve = |n: &str| -> Option<ValueTy> { env.vty_of_name_in(n, owner) };
    match te {
        crate::ast::TypeExpr::TName(n) => {
            if let Some(t) = binders.get(n) {
                return t.clone();
            }
            match tyvars.iter().position(|t| t == n) {
                Some(k) => ValueTy::Var((k + 1) as u32),
                None => match resolve(n) {
                    Some(t) => t,
                    // An unbound name is a free type variable: give it the next
                    // placeholder position after the declaration's own parameters.
                    None => {
                        let idx = match free.iter().position(|f| f == n) {
                            Some(i) => i,
                            None => {
                                free.push(n.clone());
                                free.len() - 1
                            }
                        };
                        ValueTy::Var((tyvars.len() + 1 + idx) as u32)
                    }
                },
            }
        }
        crate::ast::TypeExpr::TApp(head, args) => {
            if let Some(ValueTy::Var(id)) | Some(ValueTy::TyConVar(id)) = binders.get(head) {
                let vargs: Vec<ValueTy> = args
                    .iter()
                    .map(|a| data_field_vty_binders(env, tyvars, a, free, owner, binders))
                    .collect();
                return ValueTy::TyConApp(*id, vargs);
            }
            // A synonym HEAD expands to its target (`type L = List` makes
            // `L Int` mean `List Int`), so both spellings denote one type.
            let (head, args) = env.expand_alias_head(head, args.clone());
            let vargs: Vec<ValueTy> = args
                .iter()
                .map(|a| data_field_vty_binders(env, tyvars, a, free, owner, binders))
                .collect();
            // A type PARAMETER applied as a constructor (`m b` in
            // `data K m a b`) becomes a type-constructor application whose head
            // is the parameter's var id. A concrete constructor stays `App`.
            if let Some(k) = tyvars.iter().position(|t| *t == head) {
                ValueTy::TyConApp((k + 1) as u32, vargs)
            } else {
                ValueTy::Con(env.intern(&head), env.tycon_owner_in(&head, owner), vargs)
            }
        }
        crate::ast::TypeExpr::TFunc(args, ret) => {
            let mut ty = data_field_vty_binders(env, tyvars, ret, free, owner, binders);
            for a in args.iter().rev() {
                let arg = data_field_vty_binders(env, tyvars, a, free, owner, binders);
                ty = ValueTy::thunk(arg, ty);
            }
            ty
        }
        crate::ast::TypeExpr::TForall(bound, inner) => {
            // A direct forall field type is a `ValueTy::Forall`. Bound ids sit
            // above the declaration's parameter/free placeholders (`Var(1..)`)
            // so they cannot collide with field parameters.
            let base = 1024u32;
            let mut vars = Vec::with_capacity(bound.len());
            let mut inner_binders = binders.clone();
            for (i, name) in bound.iter().enumerate() {
                let id = base + i as u32;
                vars.push((id, name.clone()));
                inner_binders.insert(name.clone(), ValueTy::Var(id));
            }
            let (constraints, body_te) = match inner.as_ref() {
                crate::ast::TypeExpr::TConstrained(cs, body) => {
                    let cons = cs
                        .iter()
                        .filter_map(|(class, name)| match inner_binders.get(name) {
                            Some(ValueTy::Var(id)) | Some(ValueTy::TyConVar(id)) => {
                                Some((class.clone(), *id))
                            }
                            Some(ValueTy::TyConApp(id, _)) => Some((class.clone(), *id)),
                            _ => None,
                        })
                        .collect();
                    (cons, body.as_ref())
                }
                other => (Vec::new(), other),
            };
            let body = data_field_vty_binders(env, tyvars, body_te, free, owner, &inner_binders);
            ValueTy::Forall(Box::new(PolyTy {
                vars,
                constraints,
                body,
            }))
        }
        crate::ast::TypeExpr::TConstrained(_, inner) => {
            data_field_vty_binders(env, tyvars, inner, free, owner, binders)
        }
        crate::ast::TypeExpr::TUnboxedTuple1(a) => {
            let a = data_field_vty_binders(env, tyvars, a, free, owner, binders);
            ValueTy::UnboxedTuple1(Box::new(a))
        }
        crate::ast::TypeExpr::TUnboxedTuple2(a, b) => {
            let a = data_field_vty_binders(env, tyvars, a, free, owner, binders);
            let b = data_field_vty_binders(env, tyvars, b, free, owner, binders);
            ValueTy::UnboxedTuple2(Box::new(a), Box::new(b))
        }
        crate::ast::TypeExpr::TUnboxedTuple3(a, b, c) => {
            let a = data_field_vty_binders(env, tyvars, a, free, owner, binders);
            let b = data_field_vty_binders(env, tyvars, b, free, owner, binders);
            let c = data_field_vty_binders(env, tyvars, c, free, owner, binders);
            ValueTy::UnboxedTuple3(Box::new(a), Box::new(b), Box::new(c))
        }
    }
}

/// Substitute a parameterized record's type params into a field type
/// (`data Kleisli m a b = Kleisli { unKleisli: a -> m b }` → projecting `unKleisli` off
/// `Kleisli Maybe Double Double` yields `Double -> Maybe Double`). The env's field
/// types carry PLACEHOLDER ids (`Var(k)` for the k-th param, `TyConApp` heads in
/// the same id space); the record's concrete args fill them in positionally.
///
/// Exposed for lowering's record-ctor expected threading (`Kleisli (fn x ->
/// return (f x))` threads the substituted field type into the field value).
pub(crate) fn substitute_field_params(fty: &ValueTy, args: &[ValueTy]) -> ValueTy {
    fn sub(ty: &ValueTy, args: &[ValueTy]) -> ValueTy {
        match ty {
            ValueTy::Var(k) | ValueTy::TyConVar(k) => args
                .get(k.saturating_sub(1) as usize)
                .cloned()
                .unwrap_or_else(|| ty.clone()),
            ValueTy::TyConApp(f, xs) => {
                let head = args.get((*f).saturating_sub(1) as usize).cloned();
                let sub_args = xs.iter().map(|x| sub(x, args)).collect();
                match head {
                    // THE HEAD'S OWN ARGUMENTS COME FIRST.
                    //
                    // `m b` is `TyConApp(m, [b])`; with `m := MyK Maybe` the
                    // whole thing is `MyK Maybe b`, not `MyK b`. Dropping the
                    // bound head's arguments also deleted them from the
                    // CONSTRUCTION's result type, which is how a record with
                    // arity 3 came back with ONE argument.
                    //
                    // MEASURED (`data MyK m a b = MyK { unMyK :: a -> m b }`,
                    // `v = MyK { unMyK = \x -> Just x }`, `v.unMyK 3.0`):
                    // the projection reported `Con(MyK, [Maybe])` where GHC
                    // gives `Maybe Double`.
                    Some(ValueTy::Con(c, c_owner, bound)) => {
                        let mut all = bound;
                        all.extend(sub_args);
                        ValueTy::Con(c, c_owner, all)
                    }
                    Some(ValueTy::TyConApp(h, bound)) => {
                        let mut all = bound;
                        all.extend(sub_args);
                        ValueTy::TyConApp(h, all)
                    }
                    // An unresolved head (a fresh record type arg) carries the
                    // LIVE var id, not the placeholder id — so the substituted
                    // field type participates in live unification (`m := Maybe`)
                    // and lowering's expected threading can bind it.
                    Some(ValueTy::Var(v)) => ValueTy::TyConApp(v, sub_args),
                    Some(ValueTy::TyConVar(v)) => ValueTy::TyConApp(v, sub_args),
                    _ => ValueTy::TyConApp(*f, sub_args),
                }
            }
            ValueTy::Thunk(a, r) => ValueTy::thunk(sub(a, args), sub(r, args)),
            ValueTy::Con(n, owner, a) => {
                ValueTy::Con(n.clone(), *owner, a.iter().map(|x| sub(x, args)).collect())
            }
            t => t.clone(),
        }
    }
    sub(fty, args)
}

/// Infer an expression that must yield exactly one output and no inputs — a
/// constant or a per-block value. Signal-rate constants (literals) are coerced
/// to their value type; returns the resulting `ValueTy`.
fn infer_const_value(ctx: &mut Ctx, e: &Expr) -> Result<ValueTy, CompileError> {
    infer_const_value_expected(ctx, e, None)
}

/// [`infer_const_value`] with an optional expected value type threaded into `e`'s
/// own inference. A record field value (`unKleisli: \ x -> return (f x)`) is a
/// result-directed method container, so the declared field type must be visible
/// while it infers — see the record-constructor arm of `infer_apply_impl`.
fn infer_const_value_expected(
    ctx: &mut Ctx,
    e: &Expr,
    expected: Option<&ValueTy>,
) -> Result<ValueTy, CompileError> {
    let span = e.span();
    let t = infer_expr_expected(ctx, e, expected.cloned())?;
    if t.arity_in() != 0 || t.arity_out() != 1 {
        return Err(CompileError::Type {
            msg: format!(
                "expected a constant or value expression, got arity {}->{}",
                t.arity_in(),
                t.arity_out()
            ),
            span,
        });
    }
    let ch = &t.vty;
    Ok(ch.clone())
}

/// Resolve a definition name to the fragment-valued definition it dispatches
/// to, following func-value alias chains (`fref = f` where `f` is a lambda
/// literal). Returns `None` when the name is not a fragment-valued definition.
///
/// A name is fragment-valued when its body is a lambda literal, an Anchor with
/// λ-parameters (compiled to a fragment when referenced as a value), an
/// application that produces a closure (`add3 = add 3.0`), or a reference chain
/// that reaches one. This mirrors `is_closure_def` in `reduce.rs` (which keeps
/// such applications un-β-reduced for runtime dispatch).
fn fragment_target(
    decls: &HashMap<String, Decl>,
    name: &str,
    seen: &mut HashSet<String>,
) -> Option<String> {
    if !seen.insert(name.to_string()) {
        return None;
    }
    match decls.get(name) {
        Some(Decl::Eval { body, .. }) if leading_lambda_count(body) == 0 => match body {
            Expr::Apply { .. } => Some(name.to_string()),
            Expr::Ref(next, _, _) => fragment_target(decls, next, seen),
            _ => None,
        },
        Some(decl @ Decl::Eval { .. }) if decl.arity() > 0 => Some(name.to_string()),
        _ => None,
    }
}

/// Collect the names of fragment-valued definitions reachable from `decls`
/// (top-level decls and their nested `where` decls).
/// Collect every `let`-bound definition inside `e`, recursively (a `let` may be
/// nested inside another `let`'s body).
fn collect_let_decls<'a>(e: &'a Expr, out: &mut Vec<&'a Decl>) {
    match e {
        Expr::Let { decls, body, .. } => {
            for d in decls {
                if !d.is_type_declaration() {
                    out.push(d);
                    collect_let_decls(d.body(), out);
                }
            }
            collect_let_decls(body, out);
        }
        Expr::Apply { callee, arg, .. } => {
            collect_let_decls(callee, out);
            collect_let_decls(arg, out);
        }
        Expr::Lambda { body, .. } => collect_let_decls(body, out),
        Expr::Neg(inner, _) | Expr::Annot { expr: inner, .. } => collect_let_decls(inner, out),
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_let_decls(scrutinee, out);
            for arm in arms {
                for (gs, b) in &arm.guards {
                    for g in gs {
                        match g {
                            crate::ast::Guard::Bool(e) | crate::ast::Guard::Pat(_, e) => {
                                collect_let_decls(e, out)
                            }
                            crate::ast::Guard::Let(ds) => {
                                for d in ds {
                                    if !d.is_type_declaration() {
                                        out.push(d);
                                        collect_let_decls(d.body(), out);
                                    }
                                }
                            }
                        }
                    }
                    collect_let_decls(b, out);
                }
            }
        }
        Expr::FieldProject { record, .. } => collect_let_decls(record, out),
        Expr::FieldUpdate { record, value, .. } => {
            collect_let_decls(record, out);
            collect_let_decls(value, out);
        }
        Expr::Ctor { fields, .. } => {
            for (_, f) in fields {
                collect_let_decls(f, out);
            }
        }
        _ => {}
    }
}

fn fragment_valued_names(decls: &[Decl]) -> HashSet<String> {
    let mut all: Vec<&Decl> = Vec::new();
    for d in decls {
        all.push(d);
        for wd in d.where_decls() {
            all.push(wd);
        }
        // A `let`-bound definition is a graph NODE too. Omitting it was the first
        // half of the local-recursion defect: `let f x = … f …` was never a node,
        // so no cycle could close and lowering then inlined the body into itself
        // until the compiler overflowed the stack.
        //
        // A DECLARATION (and an `Equations` group) has no single `Expr` body, so
        // it contributes no `let`s; asking for one is `unreachable!` in `Decl::body`.
        if !d.is_type_declaration() {
            collect_let_decls(d.body(), &mut all);
        }
    }
    // INSTANCE METHODS ARE FUNCTIONS, so they are graph NODES like any other.
    //
    // Haskell 2010 has no objects with internal state: a method body is an
    // ordinary definition whose name the class declares. Leaving it out of the
    // graph was a hole, not a simplification — MEASURED: a REALTIME program
    // with `instance C T where { m x = m x }` was ACCEPTED, because `m` was
    // never a node and no cycle could close. The same program is a cycle in the
    // call graph, which is exactly what `realtime` forbids.
    let mut methods: Vec<(String, Expr)> = Vec::new();
    for d in decls {
        if let Decl::Instance { method_bodies, .. } = d {
            for (m, body) in method_bodies {
                methods.push((m.clone(), body.clone()));
            }
        }
        // A CLASS DEFAULT is a body of the same function: an instance that omits
        // the method IS this body, so recursion in it is recursion in the
        // method. The Report's own `enumFromTo` default re-enters itself, and a
        // `realtime` program that reaches it has a cyclic call graph.
        if let Decl::Class { defaults, .. } = d {
            for (m, body) in defaults {
                methods.push((m.clone(), body.clone()));
            }
        }
    }
    let mut map: HashMap<String, Decl> = HashMap::new();
    for d in all {
        map.insert(d.name().to_string(), d.clone());
    }
    let mut names = HashSet::new();
    for d in map.values() {
        // EVERY value definition is a node: a self-referential VALUE
        // (`a = a`, `a = b; b = a`, `fibs = 0.0 : (1.0 : fibs)`) is recursion in
        // the same call graph, and omitting it let lowering INLINE the body and
        // leave its self-reference an unbound register (`fibs` answered the
        // second element for the whole list; `a = a` produced no value at all).
        if matches!(d, Decl::Eval { .. }) {
            names.insert(d.name().to_string());
        } else if fragment_target(&map, d.name(), &mut HashSet::new()).is_some() {
            names.insert(d.name().to_string());
        }
    }
    for (m, _) in &methods {
        names.insert(m.clone());
    }
    names
}

/// Descend `e` (a fragment-valued definition's body) collecting the
/// fragment-valued definitions it STATICALLY calls: an `Apply` whose callee is
/// an unshadowed reference to a fragment-valued name yields the edge
/// `src → callee`. Nested lambda/let/match bindings shadow outer names,
/// mirroring the scope rules; the walk still descends into them so a
/// self-reference through an anonymous inner lambda
/// (`a = fn x -> (fn y -> a y) 1.0`) is caught.
fn collect_static_calls(
    e: &Expr,
    src: &str,
    bound: &HashSet<String>,
    nodes: &HashSet<String>,
    out: &mut Vec<(String, String)>,
) {
    match e {
        // `do` is desugared away; a stray one is walked so its calls still count.
        Expr::Do { stmts, result, .. } => {
            for st in stmts {
                match st {
                    crate::ast::DoStmt::Bind(_, x) | crate::ast::DoStmt::Stmt(x) => {
                        collect_static_calls(x, src, bound, nodes, out);
                    }
                    crate::ast::DoStmt::Let(ds) => {
                        for d in ds {
                            if !d.is_type_declaration() {
                                collect_static_calls(d.body(), src, bound, nodes, out);
                            }
                        }
                    }
                }
            }
            collect_static_calls(result, src, bound, nodes, out);
        }
        Expr::Apply { callee, arg, .. } => {
            // Every reference is walked; a named callee is an edge through the
            // `Expr::Ref` arm below, and an argument position counts too:
            // `fibs = 0.0 : fibs` names itself as an ARGUMENT, not as a callee,
            // and it is just as recursive as `f x = f x` (a self-referential
            // value has to live in a shared cell, not be inlined once).
            collect_static_calls(callee, src, bound, nodes, out);
            collect_static_calls(arg, src, bound, nodes, out);
        }
        Expr::Ref(name, _, _) => {
            if !bound.contains(name) && nodes.contains(name) {
                out.push((src.to_string(), name.clone()));
            }
        }
        Expr::NumericLit(..) | Expr::Ch(_, _) => {}
        Expr::Neg(inner, _) => collect_static_calls(inner, src, bound, nodes, out),
        Expr::Let { decls, body, .. } => {
            // A `let` binding shadows its own name ONLY inside its own
            // body, and its right-hand side sees the ENCLOSING scope for
            // OTHER names: `let x = from 10.0 in …` references the TOP-LEVEL
            // `from`, which the old blanket `inner` shadowing treated as bound
            // and therefore dropped from the call graph (`headv (let x = from
            // 10.0 in x)` lost the `headv → from` edge and lowering inlined
            // `from` into the let instead of using its shared cell).
            let mut inner = bound.clone();
            for d in decls {
                inner.insert(d.name().to_string());
            }
            for d in decls {
                // A `let`-bound decl's OWN calls are attributed to it, not to the
                // enclosing definition. With `src` left as the outer name, a
                // local `g`'s self-call was recorded as `f → g` — an edge that
                // closes no cycle — so `let`/`where` recursion escaped the check
                // and runaway lowering overflowed the compiler's stack.
                //
                // The group is recursive (Haskell 2010), so sibling let-bound
                // names are in scope for a binding's body; a sibling is a node
                // in its OWN right, so filtering by `nodes.contains` keeps the
                // real edges and drops only the bindings' own shadowing of an
                // outer name with the SAME spelling as a node.
                let mut rebind: HashSet<String> = HashSet::new();
                for other in decls {
                    if other.name() != d.name() && !nodes.contains(other.name()) {
                        rebind.insert(other.name().to_string());
                    }
                }
                let mut d_bound = bound.clone();
                d_bound.extend(rebind);
                collect_static_calls(d.body(), d.name(), &d_bound, nodes, out);
            }
            collect_static_calls(body, src, &inner, nodes, out);
        }
        Expr::Ctor { fields, .. } => {
            for (_, fe) in fields {
                collect_static_calls(fe, src, bound, nodes, out);
            }
        }
        Expr::Void(_) => {}
        Expr::Annot { expr, .. } => collect_static_calls(expr, src, bound, nodes, out),
        Expr::FieldProject { record, .. } => collect_static_calls(record, src, bound, nodes, out),
        Expr::FieldUpdate { record, value, .. } => {
            collect_static_calls(record, src, bound, nodes, out);
            collect_static_calls(value, src, bound, nodes, out);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_static_calls(scrutinee, src, bound, nodes, out);
            for arm in arms {
                let mut inner = bound.clone();
                for v in pattern_vars(&arm.pattern) {
                    inner.insert(v);
                }
                for (gs, b) in &arm.guards {
                    let mut gbound = inner.clone();
                    for g in gs {
                        match g {
                            crate::ast::Guard::Bool(e) | crate::ast::Guard::Pat(_, e) => {
                                collect_static_calls(e, src, &gbound, nodes, out);
                            }
                            crate::ast::Guard::Let(ds) => {
                                for d in ds {
                                    inner.insert(d.name().to_string());
                                    gbound.insert(d.name().to_string());
                                }
                                for d in ds {
                                    if !d.is_type_declaration() {
                                        collect_static_calls(d.body(), src, &gbound, nodes, out);
                                    }
                                }
                            }
                        }
                        if let crate::ast::Guard::Pat(p, _) = g {
                            for v in pattern_vars(p) {
                                gbound.insert(v);
                            }
                        }
                    }
                    collect_static_calls(b, src, &gbound, nodes, out);
                }
            }
        }
        Expr::Lambda { param, body, .. } => {
            let mut inner = bound.clone();
            inner.insert(param.name.clone());
            collect_static_calls(body, src, &inner, nodes, out);
        }
        Expr::ActorParam { default, .. } => {
            if let Some(d) = default {
                collect_static_calls(d, src, bound, nodes, out);
            }
        }
    }
}

/// Reject recursion between first-class function definitions.
///
/// v1's strict contract forbids recursive calls: every runtime dispatch chain
/// must terminate, so the runtime call stack is statically bounded. This
/// syntactic pass builds the static call graph over fragment-valued
/// definitions (lambda literals, λ-parameter anchors, and closure-producing
/// applications like partial application) — an edge `A → B` when `A`'s body
/// calls `B` by name — and rejects any cycle with a compile error. Only
/// STATIC named calls are tracked: a higher-order parameter (`f` in
/// `twice = fn f x -> f (f x)`) dispatches whatever closure the caller
/// passes, and is not itself a recursion source.
fn check_recursion(decls: &[Decl]) -> Result<(), CompileError> {
    let (mut nodes, edges) = decl_call_graph(decls);
    // A BANG binding (`let !x = x`) is diagnosed by LOWERING with its own
    // message ("a bang binding cannot be recursive"), so it is not this
    // call-graph judgement's subject.
    let mut all_bang: HashSet<String> = HashSet::new();
    for d in decls {
        if d.is_bang() {
            all_bang.insert(d.name().to_string());
        }
        for wd in d.where_decls() {
            if wd.is_bang() {
                all_bang.insert(wd.name().to_string());
            }
        }
        if !d.is_type_declaration() {
            let mut lets = Vec::new();
            collect_let_decls(d.body(), &mut lets);
            for ld in lets {
                if ld.is_bang() {
                    all_bang.insert(ld.name().to_string());
                }
            }
        }
    }
    let edges: Vec<(String, String)> = edges
        .into_iter()
        .filter(|(src, dst)| !all_bang.contains(src) && !all_bang.contains(dst))
        .collect();
    nodes.retain(|n| !all_bang.contains(n));
    // Self-recursion is a self-loop; report it directly for a clear message.
    //
    // Every node is examined, not just the top-level ones: a `where`/`let`
    // helper is absent from `decls`, and skipping it was the third half of the
    // local-recursion defect — the EDGE `f → f` existed but the loop below never
    // looked at `f`, so the cycle was never reported and lowering ran away.
    let mut all: Vec<&Decl> = Vec::new();
    for d in decls {
        all.push(d);
        for wd in d.where_decls() {
            all.push(wd);
        }
        if !d.is_type_declaration() {
            collect_let_decls(d.body(), &mut all);
        }
    }
    for d in all {
        let name = d.name();
        if !nodes.contains(name) {
            continue;
        }
        // A BANG binding's self-reference is diagnosed by lowering with its
        // own message ("a bang binding cannot be recursive"), before this
        // call-graph judgement; skipping it here keeps that diagnostic.
        if d.is_bang() {
            continue;
        }
        if edges.iter().any(|(src, dst)| src == name && dst == name) {
            return Err(CompileError::Type {
                msg: format!("recursive function call: `{name}` calls itself"),
                span: d.body().span(),
            });
        }
    }
    // A METHOD is a function, so its self-call is the same cycle. The message
    // says "method" because that is the surface name the program wrote.
    for d in decls {
        let bodies: Vec<(String, Expr)> = match d {
            Decl::Instance { method_bodies, .. } => method_bodies.clone(),
            Decl::Class { defaults, .. } => defaults.clone(),
            _ => Vec::new(),
        };
        for (m, body) in bodies {
            if edges.iter().any(|(src, dst)| src == &m && dst == &m) {
                return Err(CompileError::Type {
                    msg: format!("recursive method call: `{m}` calls itself"),
                    span: body.span(),
                });
            }
        }
    }
    // DFS over the call graph; a back edge into a node still being visited is
    // a cycle.
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    fn dfs(
        n: &str,
        edges: &[(String, String)],
        visiting: &mut HashSet<String>,
        visited: &mut HashSet<String>,
    ) -> Result<(), CompileError> {
        if visited.contains(n) {
            return Ok(());
        }
        visiting.insert(n.to_string());
        for (src, dst) in edges {
            if src == n {
                if visiting.contains(dst.as_str()) {
                    return Err(CompileError::Type {
                        msg: format!(
                            "recursive function call: `{n}` calls `{dst}` (cyclic call graph)"
                        ),
                        span: Span::new(0, 0),
                    });
                }
                dfs(dst.as_str(), edges, visiting, visited)?;
            }
        }
        visiting.remove(n);
        visited.insert(n.to_string());
        Ok(())
    }
    // Every NODE is a start point, not just the top-level names: a `where`/`let`
    // helper lives in `all`, and a cycle between two of them (`a x = b x; b x =
    // a x`) would never be visited if only `decls` seeded the search.
    for n in nodes.iter() {
        dfs(n.as_str(), &edges, &mut visiting, &mut visited)?;
    }
    Ok(())
}

/// Build the class-var signature pattern for the container argument: `f a`
/// becomes `App("f", [fresh])` so `match_ctor_pattern` unifies the type-var
/// slots against the concrete constructor application. The caller computed
/// `idx` via [`TypeEnv::class_var_arg_index`], so the argument is always a
/// `TApp` headed by the class variable.
fn class_var_pattern(ctx: &mut Ctx, sig: &crate::ast::TypeExpr, idx: usize) -> ValueTy {
    // A class context constrains the body; the container lives in the body's
    // argument list.
    let sig = match sig {
        crate::ast::TypeExpr::TConstrained(_, inner) => inner.as_ref(),
        other => other,
    };
    let container_te = match sig {
        crate::ast::TypeExpr::TFunc(args, _) => args.get(idx).cloned(),
        _ => None,
    };
    match container_te {
        Some(crate::ast::TypeExpr::TApp(head, type_args)) => {
            let fresh: Vec<ValueTy> = type_args.iter().map(|_| ctx.fresh_vty()).collect();
            // The head IS the class variable, and `match_ctor_pattern` recognises
            // it BY NAME: its first test is `ValueTy::Con(f, ..) if f.is(env,
            // class_var)`. A `TyConApp(fresh_id, ..)` here fails that test, so
            // every `*>`/`>>=`/`fmap` container — including the Prelude's own
            // default bodies — stopped resolving (MEASURED: the whole Prelude
            // failed to load with ``cannot resolve method `*>` of `Applicative`:
            // the argument type does not apply `f` ``). The nominal spelling is
            // therefore the correct one for a PATTERN: it is never unified as a
            // concrete type, only matched name-first and then discarded.
            ValueTy::Con(
                ctx.env.intern(&head),
                ctx.env.tycon_owner_in(&head, ctx.module),
                fresh,
            )
        }
        _ => unreachable!(
            "class_var_pattern requires a TApp at container_idx (class_var_arg_index guarantees it)"
        ),
    }
}

/// Infer a typeclass method's argument or body expression (labeled by `what`
/// for error messages): it must produce a single output channel that is either
/// a value channel ([`Rate::Value`]) or a bare Double/Int literal (value-
/// compatible in v1). Genuine signal computations (`sin 1.0`, arithmetic)
/// cannot flow through the value track, so they are rejected here — at
/// inference, with a clear message — rather than failing obscurely during
/// lowering.
fn infer_method_value_vty(ctx: &mut Ctx, e: &Expr, what: &str) -> Result<ValueTy, CompileError> {
    infer_method_value_vty_expected(ctx, e, what, None)
}

/// [`infer_method_value_vty`] with an expected value type (used for
/// result-directed typeclass dispatch inside method-call arguments).
fn infer_method_value_vty_expected(
    ctx: &mut Ctx,
    e: &Expr,
    _what: &str,
    expected: Option<ValueTy>,
) -> Result<ValueTy, CompileError> {
    let span = e.span();
    let t = infer_expr_expected(ctx, e, expected)?;
    if t.arity_in() != 0 || t.arity_out() != 1 {
        return Err(CompileError::Type {
            msg: format!(
                "expected a constant or value expression, got arity {}->{}",
                t.arity_in(),
                t.arity_out()
            ),
            span,
        });
    }
    match &t.vty {
        // A Buffer is an ordinary value: a 0→1 Buffer expression is a valid
        // value-track operand. Numeric literals stay Int/Double (their `Buffer`
        // typing is the signal-constant compatibility), everything else resolves
        // to the registry's buffer type.
        b if b.is_buffer(&ctx.env) => match e {
            Expr::NumericLit(crate::ast::NumericLit::Integer(_), _) => {
                Ok(ValueTy::int_ty(&ctx.env))
            }
            Expr::NumericLit(crate::ast::NumericLit::Fractional(..), _) => {
                Ok(ValueTy::double_ty(&ctx.env))
            }
            _ => Ok(ctx.env.buffer_vty()),
        },
        vty => Ok(vty.clone()),
    }
}

/// Whether `e` is a bare reference to a nullary method of `class_name` (e.g./// `mempty` in `mappend xs mempty`) — such an argument resolves by the selector
/// argument's concrete type.
fn is_bare_nullary_method_ref(ctx: &Ctx, e: &Expr, class_name: &str) -> bool {
    match e {
        Expr::Ref(name, _, _) => ctx
            .env
            .is_nullary_method(class_name, name.as_str(), ctx.module),
        _ => false,
    }
}

/// Pick the concrete type a METHOD's class variable must be, from the shape of
/// an expected function type.
///
/// The search walks the argument types only. A class variable that occurs ONLY
/// in the result cannot be solved from a caller's expectation (the expectation
/// describes the RESULT of the call, i.e. what the method RETURNS, not what it
/// takes), so that case falls through to the "requires an argument"
/// diagnostic — which is the honest report.
pub(crate) fn method_value_dispatch_env(
    env: &crate::types::ty::TypeEnv,
    expected: &ValueTy,
) -> Option<(String, ValueTy)> {
    let args = match expected {
        ValueTy::Thunk(..) => crate::types::ty::flatten_thunk(expected).0,
        _ => return None,
    };
    for cand in args.iter() {
        if matches!(cand, ValueTy::Var(_) | ValueTy::TyConVar(_)) {
            continue;
        }
        if let Some(name) = env.type_name_of_vty(cand) {
            return Some((name, (*cand).clone()));
        }
    }
    None
}

/// Bind a constraint instance's head args from the LEADING args of the
/// call-site concrete container (`instance (Monad m) => Arrow (Kleisli m)`:
/// `Kleisli Maybe Double Double` + head `Kleisli m` → `m := Maybe`), recording
/// each binding in `ctx.type_var_bindings`, then discharge every constraint by
/// instance lookup of the bound type. A head arg that is still an unresolved
/// type variable at the call site is DEFERRED (recorded, not checked): the
/// concrete binding emerges when the surrounding expression's type is pinned
/// (a `match` on `m b`), and the constraint is then discharged by the body's
/// own resolution. Returns the instance's `(head_args, constraints)` (both
/// empty for a non-constraint instance).
#[allow(clippy::type_complexity)]
fn bind_constraint_instance(
    ctx: &mut Ctx,
    class_name: &str,
    ctor: &str,
    container_vty: &ValueTy,
    span: Span,
) -> Result<(Vec<String>, Vec<(String, String)>), CompileError> {
    let inst = ctx.env.instance_of(class_name, ctor, ctx.module).cloned();
    let (head_args, constraints) = match &inst {
        Some(i) => (i.head_args.clone(), i.constraints.clone()),
        None => (vec![], vec![]),
    };
    // A NEWTYPE head carries its arguments in `Newtype`, not `Con` — GHC
    // declares `IO`/`ST s`/`STM` as newtypes, so a partial instance head
    // (`instance Monad (ST s)`) must read `s` from the newtype's arguments.
    let concrete_args = match container_vty {
        ValueTy::Con(_, _, a) => a.clone(),
        _ => vec![],
    };
    for (k, hv) in head_args.iter().enumerate() {
        if let Some(ca) = concrete_args.get(k) {
            ctx.bind_head_arg(hv.clone(), ca.clone());
        } else {
            return Err(CompileError::Type {
                msg: format!("head argument `{hv}` of `{ctor}` is not concrete at the call site"),
                span,
            });
        }
    }
    for (cclass, cv) in &constraints {
        let bound = ctx
            .head_arg(cv)
            .cloned()
            .ok_or_else(|| CompileError::Type {
                msg: format!("constraint `{cclass} {cv}` has an unbound type variable"),
                span,
            })?;
        // An ARITY-0 class (`Ix i`) keys its instances by the FULL applied type
        // (`Tuple2 Int Int`), so asking only for the head (`Tuple2`) reports "no
        // instance of Ix for type Tuple2" for a type that HAS one. A constructor
        // class (`Monad m`) keys by the head. Both spellings are tried, exactly
        // as the constraint check below does — this arm used to look at the head
        // alone, which is why `runSTArray`'s frozen index lost its `Ix`.
        let resolved = ctx.subst.resolve_value(&bound);
        let arity = ctx.class_of(cclass.as_str()).map(|c| c.arity).unwrap_or(0);
        let full = crate::types::ty::value_type_key(&ctx.env, &resolved);
        let head = ctx.env.type_name_of_vty(&resolved);
        if let Some(shown) = full.clone().or_else(|| head.clone()) {
            // WHERE THE CONTEXT IS ASKED (§4.3.2 vs §5.5.2).
            //
            // §5.5.2 scopes a body's NAMES to the module that wrote it, and the
            // name lookups above obey it. Its CONTEXT is a different question:
            // §4.3.2 makes instance selection GLOBAL. `Ix (Tuple2 a b)` is
            // written in `Data.Ix` under `(Ix a, Ix b)`; once the call site
            // binds `a := Idx`, the constraint `Ix Idx` is about the CALLER's
            // type, declared in the caller's module — and `Data.Ix` neither
            // imports it nor should have to. Measured: a user `Ix Idx` was
            // reported as missing while it was declared in the program.
            //
            // So a body the type checker already SELECTED discharges its
            // context against the whole registry (one table per compilation,
            // `symbols`). Every other site keeps the import-graph rule, which
            // is what stops a module from using an instance it never imported.
            let visible = |class: &str, key: &str| {
                std::iter::once(ctx.module)
                    .chain(ctx.ctx_scopes.iter().copied())
                    .any(|m| ctx.env.instance_of(class, key, m).is_some())
            };
            let registered = (arity == 0 && full.as_deref().is_some_and(|f| visible(cclass, f)))
                || head.as_deref().is_some_and(|h| visible(cclass, h));
            if !registered && (arity == 0 || head.is_some()) {
                return Err(CompileError::Type {
                    msg: format!(
                        "no instance of `{cclass}` for type `{shown}` (constraint of `{class_name}`)"
                    ),
                    span,
                });
            }
        }
        // An unresolved type variable defers the discharge to the point where
        // the head arg becomes concrete (the body's own method resolution).
    }
    Ok((head_args, constraints))
}

/// How a method signature's class variable is substituted while the signature
/// is converted to concrete value types.
#[derive(Debug, Clone)]
pub enum ClassVarSubst {
    /// A type-constructor NAME the caller resolved by the selector's head
    /// constructor (`List`, `Kleisli`, `Int`), together with the LEADING
    /// arguments a partial instance head binds.
    ///
    /// The arguments are what make the evidence describe the whole type:
    /// `instance (Monad m) => Arrow (Kleisli m)` is selected for
    /// `Kleisli Maybe b c`, and recording the bare name lost the `Maybe`, so the
    /// dictionary planner saw `Arrow Kleisli` — a pair no instance declares — and
    /// reported no gap for a constraint-parameterised instance it should have
    /// named. `Vec::new()` is the bare head, which is what a fully concrete
    /// instance keys by.
    Ctor(String, Vec<ValueTy>),
    /// The class variable's fully resolved TYPE (`Int`, `Tuple2 Int Int`) — an
    /// arity-0 dispatch recovered it by unification, or an instance head binds
    /// it directly.
    Ty(ValueTy),
    /// Keep the class variable LIVE as the given unification variable so a
    /// later `unify_value` can solve it from a call site's concrete argument
    /// (used by [`class_var_pattern_vty`]).
    Var(TypeVarId),
}

/// Convert one method-signature argument type into a unification PATTERN in
/// which the class variable is the live variable `class_var_var` and every
/// other type variable is fresh, so unifying the pattern against a call site's
/// concrete argument type solves the class variable (`Tuple2 i i` vs
/// `Tuple2 Int Int` → `i := Int`).
pub(crate) fn class_var_pattern_vty(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    class_var: &str,
    class_var_var: TypeVarId,
    te: &crate::ast::TypeExpr,
    mut fresh: impl FnMut() -> ValueTy,
) -> ValueTy {
    let mut vars: HashMap<String, ValueTy> = HashMap::new();
    conv(
        env,
        from,
        class_var,
        &ClassVarSubst::Var(class_var_var),
        &mut vars,
        &mut fresh,
        te,
    )
}

/// Whether a method signature's RESULT is the bare class variable itself
/// (`mempty: m`, `empty: a`) — the only shape for which a call site's expected
/// type IS the class variable's value. A signature that merely MENTIONS the
/// class variable in its result (`wrap: Double -> Tuple2 a a`) does not qualify:
/// its expected type is an application of the class variable, not the variable
/// itself, so taking it as the solved value would dispatch on the wrong key.
/// `forall`/constraint wrappers are transparent (mirrors [`sig_result_directed`]).
pub(crate) fn sig_result_is_bare_class_var_public(
    sig: &crate::ast::TypeExpr,
    class_var: &str,
) -> bool {
    sig_result_is_bare_class_var(sig, class_var)
}

fn sig_result_is_bare_class_var(sig: &crate::ast::TypeExpr, class_var: &str) -> bool {
    match sig {
        crate::ast::TypeExpr::TConstrained(_, inner) | crate::ast::TypeExpr::TForall(_, inner) => {
            sig_result_is_bare_class_var(inner, class_var)
        }
        crate::ast::TypeExpr::TName(n) => n == class_var,
        crate::ast::TypeExpr::TFunc(_, ret) => sig_result_is_bare_class_var(ret, class_var),
        _ => false,
    }
}

/// The argument an ARITY-0 method dispatch solves the class variable from.
///
/// Two criteria must agree, because the concrete type that solves the variable
/// must come from an argument whose signature type CONSTRAINS it:
///
/// 1. the argument's signature type MENTIONS the class variable — otherwise its
///    value says nothing about the instance (`pick: Bool -> Tuple2 a a -> Double`
///    must select on argument 1, not on the `Bool` at 0), and
/// 2. the argument is not a bare nullary method reference — `mappend mempty xs`
///    must select on `xs`, even though `mappend: m -> m -> m` mentions the class
///    variable at both positions.
///
/// A signature with no class-var argument at all (`show: a`, `empty: a`) has no
/// mentioning index: the class variable IS the argument type, so the first
/// argument that is not a nullary method reference selects. `None` when only
/// nullary method references are available (the caller reports it).
pub(crate) fn class_var_selector_index(
    sig: &crate::ast::TypeExpr,
    class_var: &str,
    n_args: usize,
    mut is_bare_nullary_method_ref: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let indices = crate::types::ty::class_var_param_indices(sig, class_var);
    if indices.is_empty() {
        return (0..n_args).find(|i| !is_bare_nullary_method_ref(*i));
    }
    indices
        .into_iter()
        .find(|i| *i < n_args && !is_bare_nullary_method_ref(*i))
}

/// The instance-registry key and class-variable substitution for a class-method
/// dispatch, given the method's resolved CONTAINER type `selector_ty` (the
/// expected result type for a result-directed method, the selector argument's
/// type otherwise).
///
/// For an ARITY-0 class (`C i`) the selector's head constructor cannot identify
/// the instance: `C Int` and `C (Tuple2 Int Int)` share the head `Tuple2`. The class
/// variable is therefore recovered by UNIFYING the method's class-var parameter
/// pattern (`Tuple2 i i` in `index: Tuple2 i i -> ...`) against the selector's
/// concrete type (`Tuple2 Int Int` -> `i := Int`) and rendered canonically
/// ([`crate::types::ty::value_type_key`]: `Int`, `Tuple2 Int Int`) -- exactly the
/// spelling a fully concrete instance head registers under
/// ([`crate::render::render_type_key`]). A signature with no class-var
/// parameter (`mempty: m`) takes the class variable to BE the selector type.
///
/// Falls back to the selector's head-constructor name when the solved type has
/// no registered instance (a bare-constructor head such as `Monoid List`
/// answers a `List Double` selector) or when the class variable stays unsolved
/// (an open selector type) -- that is the pre-unification behaviour and keeps
/// `Eq`/`Ord`/`Monoid` dispatch unchanged. A constructor class (arity >= 1) is
/// always keyed by the head name; its partial head args are restored separately
/// ([`prepend_instance_head_args`]).
///
/// Requires a concrete selector type: `None` when neither the solved type nor
/// the head constructor is known.
/// Raise the demands an instance's CONTEXT states, with the instance HEAD's
/// arguments substituted in (Haskell 2010 §4.3.2/§4.3.4).
///
/// A contextual instance is a CONDITIONAL fact: `instance (Ix i, Eq e) => Eq
/// (Array i e)` says "`Eq (Array i e)` holds given `Ix i` and `Eq e`". Selecting
/// it therefore OBLIGES the caller to those demands — and they are what makes
/// the instance's type arguments RECOVERABLE, which is exactly what was missing
/// (OD-178).
///
/// MEASURED, and the reason this exists: GHC 9.10.3 compiles and answers `True`
/// for `(listArray ((0,0),(0,0)) [1.0]) == (listArray …)`. The element literal's
/// variable is not constrained by `arrayFromList` (`Ix i => (i,i) -> [e] -> Array
/// i e` says nothing about `e`), so without these demands nothing ever mentions
/// it. It is then not AMBIGUOUS — §4.3.4 would default that — it is never ASKED
/// about. `Eq e` from this context becomes `Eq Var`, `Var` is the literal's own
/// variable with a `Fractional Var`, and that set contains a numeric class, so
/// §4.3.4(p2/p3) applies and the element defaults to `Double`. That is the whole
/// route from the instance to the concrete record lowering needs.
///
/// The demands are pushed as RESIDUALS, not selections: the instance chosen here
/// is concrete but its CONTEXT's variables may still be open, and a residual is
/// how this pass keeps a demand alive until the substitution is final.
fn raise_context_demands(
    ctx: &mut Ctx,
    inst: &crate::types::ty::InstanceInfo,
    selected: Option<&ValueTy>,
    span: Span,
) {
    if inst.constraints.is_empty() || inst.head_args.is_empty() {
        return;
    }
    // The instance's head as a ValueTy, with its parameters as placeholders
    // (`Array i e` → `Con(Array, [Var(1), Var(2)])`). `head_args` names those
    // same parameters IN DECLARATION ORDER, which is the order this vector uses.
    let head_ty = match selected {
        // The call site already solved the head (`Array (Tuple2 Int Int) Var`):
        // its arguments are the instantiated ones, which is what the context
        // must be substituted at.
        Some(ty) => ty.clone(),
        None => inst.class_var_ty(&ctx.env, ctx.module),
    };
    let args: Vec<ValueTy> = match head_ty {
        ValueTy::Con(_, _, a) => a,
        _ => return,
    };
    if args.len() < inst.head_args.len() {
        return;
    }
    for (sup_class, var) in &inst.constraints {
        let Some(index) = inst.head_args.iter().position(|h| h == var) else {
            continue;
        };
        let argument = ctx.subst.resolve_value(&args[index]);
        // A CONTEXT VARIABLE IN PLACE OF A DICTIONARY is not a numeric literal's
        // ambiguity: `instance (Eq a) => Eq (Box a)` used at an abstract `a`
        // already has its dictionary as a parameter. The residual is only for a
        // component the defaulting stage may still fix, so a bare `Var` is what
        // is recorded — a concrete component needs no demand here (its own
        // selection was recorded where it was used).
        if let ValueTy::Var(id) = argument {
            ctx.residual.push(Residual {
                class: sup_class.clone(),
                var: id,
                span,
                literal: false,
                from: ctx.current_def.last().cloned(),
            });
        }
    }
}

pub(crate) fn method_dispatch_key(
    env: &TypeEnv,
    from: ModuleId,
    class_name: &str,
    class_var: &str,
    sig: &crate::ast::TypeExpr,
    selector_ty: &ValueTy,
    class_var_var: TypeVarId,
    fresh: impl FnMut() -> ValueTy,
) -> Option<(String, ClassVarSubst)> {
    // No concrete selector, no selection: DEFER. Measured, this is the honest
    // answer for 412 of the 714 dispatches the suite performs (`Num` 352,
    // `Eq` 52, `Ord` 4) — and every caller already treats `None` as "a residual
    // will settle it later". Choosing here is what froze a GUESS into a later
    // call site's type, which is the mechanism behind OD-61/63/65.
    //
    // GHC does the same, and its Core shows it: a polymorphic body is compiled
    // ONCE against the dictionaries it takes as PARAMETERS, and the instance is
    // chosen only where the type is concrete.
    if matches!(
        selector_ty,
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
    ) {
        return None;
    }
    let class_arity = env.class_of(class_name, from).map(|c| c.arity).unwrap_or(0);
    if class_arity == 0 {
        let solved = env
            .class_var_solved_ty(from, sig, class_var, selector_ty, class_var_var, fresh)
            .or_else(|| {
                // No parameter mentions the class variable, so the variable can
                // only be the method's RESULT — and only when the result IS the
                // bare class variable (`mempty: m`). A result that merely
                // MENTIONS it (`wrap: Double -> Tuple2 a a`) says nothing about the
                // instance, so the head-name fallback below handles it.
                let in_params = crate::types::ty::class_var_param_pattern(sig, class_var).is_some();
                if in_params || !sig_result_is_bare_class_var(sig, class_var) {
                    None
                } else {
                    Some(selector_ty.clone())
                }
            });
        if let Some(solved) = solved {
            if let Some(key) = crate::types::ty::value_type_key(env, &solved) {
                // §4.3.2: instances are GLOBAL. A body inlined from another
                // module must select the same instance there, so this asks
                // the registry, not the import graph.
                let registered = env.instance_anywhere(class_name, key.as_str()).is_some();
                if registered {
                    return Some((key, ClassVarSubst::Ty(solved)));
                }
            }
            // No instance under the full type — either because the registry
            // keys it by the HEAD constructor (a structurally derived
            // `Eq Array` answers every `Array i e`) or because the type still
            // carries variables and therefore HAS no full key
            // (`Array Var(50) Var(51)`, which is what a literal-polymorphic
            // element type makes). Either way the LOOKUP falls back to the head,
            // and the substitution must still be the SOLVED TYPE: the method's
            // signature is then instantiated at the selector's own type, so
            // `(==) :: Array i e -> Array i e -> Bool` keeps the arguments
            // instead of collapsing to `Array` with none. That collapse is what
            // produced `cannot unify Con("Array", [Var(50), Var(51)]) with
            // Con("Array", [])`. Substituting the bare head instead of the
            // solved type would type the parameter as `Con("Array", [])` and
            // reject the real argument.
            if let Some(head) = env.type_name_of_vty(&solved) {
                if env.instance_anywhere(class_name, head.as_str()).is_some() {
                    return Some((head, ClassVarSubst::Ty(solved)));
                }
            }
        }
        // An arity-0 class dispatches on the CLASS VARIABLE, never on the
        // selector's head: the selector is a PARAMETER of the method, so its
        // head belongs to the signature's shape, not to the instance. Reaching
        // here means the class variable did not solve to a concrete type.
        //
        // MEASURED (`Ix`, `rangeSize (0, 2)`): the signature is
        // `rangeSize : Tuple2 i i -> Int`, so the pattern is `Tuple2 i i` and
        // the selector is `Tuple2 Var(3) Var(4)` — the literals are still
        // `Num`-open. Solving binds `i` to a VARIABLE, no key is found, and the
        // fallback below took the selector's head `Tuple2` and its leading
        // arguments, so `i` was substituted by `Tuple2 Var Var`. The instance's
        // body then unified `i` with its own container and the occurs-check
        // reported `recursive function type: type variable 3 cannot unify with
        // Con(#13, [Var(3), Var(4)])`. The same program with a pinned literal
        // (`(0 :: Int, 2 :: Int)`) compiled, which is what isolates the fallback
        // rather than instance selection. DEFER exactly as the open-selector
        // arm above does; the residual settles `i := Int` once the literals are
        // solved, and the call site is dispatched then.
        return None;
    }
    let head = env.type_name_of_vty(selector_ty)?;
    // The LEADING arguments the instance head binds: `instance Arrow (Kleisli
    // m)` applied to `Kleisli Maybe b c` binds `m := Maybe`. They travel with the
    // evidence so the dictionary planner can name the pair it cannot build.
    let lead: Vec<ValueTy> = match selector_ty {
        ValueTy::Con(_, _, args) => {
            // §4.3.2: the instance is a GLOBAL fact, and this body may be
            // inlined from the class's own module (`RLC.Classes`), which sits
            // BELOW the Prelude and cannot import it. A visible-only lookup
            // answered `None` there and silently dropped the head arguments, so
            // the evidence named the bare constructor.
            let n = env
                .instance_of(class_name, head.as_str(), from)
                .or_else(|| env.instance_anywhere(class_name, head.as_str()))
                .map(|i| i.head_args.len())
                .unwrap_or(0);
            args.iter().take(n).cloned().collect()
        }
        _ => Vec::new(),
    };
    Some((head.clone(), ClassVarSubst::Ctor(head, lead)))
}

/// Whether a call to the class METHOD `name` can be dispatched by
/// `selector_ty` — the FIRST argument's static type.
///
/// This is the routing predicate for a name that is BOTH a class method and a
/// class-constrained definition. No PRELUDE name is dual any more — `!` is the
/// array accessor and `index` the pure `Ix` offset method — but the rule stays
/// for user definitions that shadow a method name: the first argument's type
/// decides, and a value whose type does not solve the method's class variable
/// routes to the definition.
///
/// It is DELIBERATELY stricter than [`method_dispatch_key`]: after solving the
/// class variable it requires a REGISTERED instance under the solved full type
/// and never falls back to the selector's head constructor name. That fallback
/// would "solve" a non-index class for a container selector and route a
/// definition call into the method path, reporting a misleading "no instance
/// of …" instead of reaching the definition.
///
/// Inference and lowering both call this helper on their own recovered
/// first-argument type (`infer_expr` / the lowerer's sandbox probe), so the two
/// passes agree on which name a call means — the invariant the T4 review
/// established for class dispatch.
pub(crate) fn first_arg_solves_class_var(
    env: &TypeEnv,
    from: ModuleId,
    name: &str,
    selector_ty: &ValueTy,
) -> bool {
    fn value_has_var(ty: &ValueTy, var: TypeVarId) -> bool {
        match ty {
            ValueTy::Var(id) | ValueTy::TyConVar(id) => *id == var,
            ValueTy::Con(_, _, args) => args.iter().any(|t| value_has_var(t, var)),
            ValueTy::Thunk(arg, ret) => value_has_var(arg, var) || value_has_var(ret, var),
            ValueTy::TyConApp(id, args) => *id == var || args.iter().any(|t| value_has_var(t, var)),
            // The element is part of the buffer type.
            _ => false,
        }
    }
    let Some(class_name) = env.class_of_method(name, from) else {
        return false;
    };
    let Some(info) = env.class_of(&class_name, from) else {
        return false;
    };
    let class_var = info.var.clone();
    let Some(sig) = info
        .methods
        .iter()
        .find(|(m, _)| m == name)
        .map(|(_, s)| s.clone())
    else {
        return false;
    };
    // The id the class variable carries INSIDE the signature pattern this
    // question builds. It lies outside the range the unification supply issues,
    // so no variable the call site mentions can collide with it, and the `Subst`
    // that binds it is local — it never escapes.
    //
    // Not a debug aid: this is the identity the solver is asked about.
    const CLASS_VAR_MARKER: TypeVarId = TypeVarId::MAX;
    let mut next = 0u32;
    let mut fresh = || {
        next += 1;
        ValueTy::Var(next)
    };
    let key = if info.arity == 0 {
        env.class_var_solved_ty(
            from,
            &sig,
            &class_var,
            selector_ty,
            CLASS_VAR_MARKER,
            &mut fresh,
        )
        .and_then(|solved| {
            debug_assert!(
                !value_has_var(&solved, CLASS_VAR_MARKER),
                "the class-variable marker leaked into a method dispatch key"
            );
            crate::types::ty::value_type_key(env, &solved)
        })
    } else {
        // A constructor class (`Functor f`) dispatches by the container head.
        env.type_name_of_vty(selector_ty)
    };
    let Some(key) = key else {
        return false;
    };
    env.instance_of(&class_name, key.as_str(), from).is_some()
}

/// Convert a typeclass method signature's curried argument types into concrete
/// parameter `ValueTy`s, substituting the class variable per `subst` (a
/// constructor name for constructor classes, the solved full type for an
/// arity-0 class). Type variables in the signature (`a`, `b`) map to fresh
/// unification vars, shared by name so `g : a -> b` and `xs : f a` agree on
/// `a`. Used to validate instance method bodies against the class contract.
fn signature_param_tys(
    ctx: &mut Ctx,
    class_var: &str,
    subst: &ClassVarSubst,
    sig: &crate::ast::TypeExpr,
) -> Vec<ValueTy> {
    let env = &ctx.env;
    signature_param_tys_conv(env, ctx.module, class_var, subst, sig, || {
        ValueTy::Var(ctx.bump())
    })
}

/// [`signature_param_tys`] usable from lowering (no `Ctx`): `fresh` supplies
/// fresh type variables. Exposed so the lowerer can thread expected types into
/// method-call arguments (`bind mx (fn x -> return x)`).
pub(crate) fn signature_param_tys_conv(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    class_var: &str,
    subst: &ClassVarSubst,
    sig: &crate::ast::TypeExpr,
    fresh: impl FnMut() -> ValueTy,
) -> Vec<ValueTy> {
    signature_param_and_result_tys_conv(env, from, class_var, subst, sig, fresh).0
}

/// [`signature_param_tys_conv`] plus the method's RESULT type, computed in the
/// SAME fresh-variable scope so a variable shared between a parameter and the
/// result (`compose: a b c -> a c d -> a b d`) stays linked. The result type is
/// used as the inlined body's expected type, so a default body that calls other
/// class methods (`both f g = compose (first f) (second g)`, `second k =
/// compose (compose (arr swap) (first k)) (arr swap)`) resolves their container
/// from the method's own result instead of failing with "expected type unknown".
/// `None` when the signature is not a function type (a nullary method).
pub(crate) fn signature_param_and_result_tys_conv(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    class_var: &str,
    subst: &ClassVarSubst,
    sig: &crate::ast::TypeExpr,
    mut fresh: impl FnMut() -> ValueTy,
) -> (Vec<ValueTy>, Option<ValueTy>) {
    let mut vars: HashMap<String, ValueTy> = HashMap::new();
    // A quantifier or context quantifies the WHOLE signature, so it is stripped
    // here before the arrow is read. `TypeExpr::sig_arg_count` looks through the
    // same two wrappers, so the parameter list built here and the arity the
    // application rule reports can never disagree (`f: forall b. a -> b -> a` is
    // arity 2, not the single `a -> b -> a` thunk).
    let sig = match sig {
        crate::ast::TypeExpr::TForall(_, inner) => inner,
        crate::ast::TypeExpr::TConstrained(_, inner) => inner,
        other => other,
    };
    match sig {
        crate::ast::TypeExpr::TFunc(args, ret) if !args.is_empty() => {
            let params: Vec<ValueTy> = args
                .iter()
                .map(|a| conv(env, from, class_var, subst, &mut vars, &mut fresh, a))
                .collect();
            let result = conv(env, from, class_var, subst, &mut vars, &mut fresh, ret);
            (params, Some(result))
        }
        other => (
            vec![conv(
                env, from, class_var, subst, &mut vars, &mut fresh, other,
            )],
            None,
        ),
    }
}

/// Convert a type expression to a value type, substituting the class variable
/// per `subst` and mapping each other type variable to a fresh unification
/// variable shared by name (`g : a -> b` and `xs : f a` agree on `a`).
///
/// Type names resolve through the registry ([`TypeEnv::type_entry`]): a
/// lowercase name is a type variable (one fresh variable per name), and every
/// other name is a TYPE. An undeclared uppercase name cannot reach this
/// function — [`validate_type_names`] rejects it when the environment is built
/// — so the fallback below is only the type-variable placeholder shape a data
/// field keeps for a free lowercase name.
fn conv(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    class_var: &str,
    class_var_subst: &ClassVarSubst,
    vars: &mut HashMap<String, ValueTy>,
    fresh: &mut dyn FnMut() -> ValueTy,
    te: &crate::ast::TypeExpr,
) -> ValueTy {
    match te {
        // The class variable ALONE stands for the constructor (a HEAD), never
        // for the head applied to the instance's own arguments. `f` in
        // `Functor f` is `* -> *`; spelling it `Con("IO", [fresh])` made every
        // occurrence of the bare `f` a fully applied type, so a method value
        // read as a result instead of a function ("expression expects 0
        // argument(s), got 1"). The LEADING arguments belong to an APPLICATION
        // (`f a`), which `TApp` below consumes.
        crate::ast::TypeExpr::TName(n) if n == class_var => match class_var_subst {
            // The bare class variable is the HEAD ONLY. `resolve_type_name`
            // answers with the FULLY APPLIED form (a bare `W` means `W a` for
            // every parameter — right in a type position, wrong here): splicing
            // the application's arguments onto that placeholder gave `W` TWO
            // arguments, so `fmap g m` in `instance Functor W` could not unify
            // with the real `W a`.
            ClassVarSubst::Ctor(c, lead) => {
                ValueTy::Con(env.intern(c), env.tycon_owner_in(c, from), lead.clone())
            }
            ClassVarSubst::Ty(t) => t.clone(),
            ClassVarSubst::Var(id) => ValueTy::Var(*id),
        },
        crate::ast::TypeExpr::TName(n) => match env.type_entry_in(n, from) {
            Some(TypeEntry::Variable) | None => vars.entry(n.clone()).or_insert_with(fresh).clone(),
            // A DECLARED name resolves to its registered SHAPE, and a shape's
            // parameters are PLACEHOLDERS — `List` is `Con(crate::types::ty::LIST_TY, [Var(1)])`.
            // Using that id directly as an expected type puts a live inference
            // variable and a shape parameter on the same number: `mappend ::
            // a -> a -> a` under `instance Monoid List` gave its `a` the fresh
            // id 1, which is exactly the placeholder `List`'s own shape uses,
            // so `a` unified with `List a` and the occurs-check rejected a legal
            // program. Measured: `recursive function type: type variable 1
            // cannot unify with … Con(#0, [Var(1)])`, intermittently — it
            // depended on how many variables earlier bodies had consumed.
            //
            // Freshening makes the shape's parameters FRESH every time it is
            // read, which is what "a shape is a template" has to mean; the
            // placeholder ids never reach the unifier.
            Some(_) => {
                let shape = resolve_type_name(env, from, n);
                let mut bindings: HashMap<u32, ValueTy> = HashMap::new();
                freshen_placeholders(&shape, &mut bindings, fresh)
            }
        },
        crate::ast::TypeExpr::TApp(head, args) if head == class_var => {
            let vargs: Vec<ValueTy> = args
                .iter()
                .map(|a| conv(env, from, class_var, class_var_subst, vars, fresh, a))
                .collect();
            match class_var_subst {
                ClassVarSubst::Ctor(ctor, lead) => {
                    // One representation: a constructor the registry knows gets
                    // the one `Con` shape. A name it does not know is not a
                    // constructor at all and resolves nominally. A partial head's
                    // leading arguments go FIRST, because the class variable
                    // stands for the partial application (`a := Kleisli m`).
                    // IN `from`'s SCOPE: the class variable's constructor is
                    // named by the INSTANCE's head, which belongs to the module
                    // that wrote it (§5.5.2).
                    if env.type_ctor_arity_in(ctor, from).is_some() {
                        // The head's OWN representation decides: a declared
                        // NEWTYPE (`IO`, `ST s`, `STM`) must be `Newtype(..)` in
                        // the value model, or its methods' arguments unify a
                        // `Newtype` against a `Con` and fail.
                        env.ctor_application(ctor, lead.iter().cloned().chain(vargs).collect())
                    } else {
                        resolve_type_name(env, from, ctor)
                    }
                }
                // The class variable is a fully applied type used as a
                // constructor: splice its own arguments ahead of the new ones
                // (arity-0 classes never reach this).
                ClassVarSubst::Ty(t) => match t {
                    ValueTy::Con(n, n_owner, pre) => ValueTy::Con(
                        n.clone(),
                        *n_owner,
                        pre.iter().cloned().chain(vargs).collect(),
                    ),
                    // The class variable is a VARIABLE of higher kind (`m` in
                    // `Monad m`): the applied form is `TyConApp(m, args)`, NOT
                    // the bare variable. Returning `other.clone()` here dropped
                    // the arguments, so in a GIVEN context `m a` collapsed to `m`
                    // and unifying it with `m a` became the self-referential
                    // `Var(m) ~ TyConApp(m, [a])`.
                    ValueTy::Var(id) | ValueTy::TyConVar(id) => ValueTy::TyConApp(*id, vargs),
                    other => other.clone(),
                },
                ClassVarSubst::Var(id) => ValueTy::TyConApp(*id, vargs),
            }
        }
        crate::ast::TypeExpr::TApp(head, args) if head == "(->)" && args.len() == 2 => {
            let a = conv(env, from, class_var, class_var_subst, vars, fresh, &args[0]);
            let b = conv(env, from, class_var, class_var_subst, vars, fresh, &args[1]);
            ValueTy::thunk(a, b)
        }
        crate::ast::TypeExpr::TApp(head, args) => {
            // A HIGHER-KINDED TYPE VARIABLE applied to arguments — `m a` in
            // `Monad m => m a`, `f b` in `Functor f` — is an APPLICATION OF A
            // VARIABLE, not a constructor application.
            //
            // `m` is a type variable of kind `* -> *` exactly as `a` is one of
            // kind `*` (Haskell 2010 §4.1.2 draws no distinction), so `m a` must
            // be `TyConApp(m, [a])`. Spelling it as `Con("m", [a])` made the name
            // `m` into a CONCRETE constructor, so `m Double` could never unify
            // with `Maybe Double`:
            //
            //   cannot unify value type Con("m", [Double]) with Con("Maybe", [Double])
            //
            // That is the whole reason a constrained definition could not be
            // instantiated at a concrete type. The same failure appears for a
            // user class (`Con("w", [Double])` vs `Con("Boxed", [Double])`), so
            // this is the general variable-application rule, not a `Monad`
            // special case.
            if matches!(env.type_entry(head), Some(TypeEntry::Variable) | None) && head != class_var
            {
                let id = match vars.get(head.as_str()) {
                    Some(ValueTy::Var(v)) | Some(ValueTy::TyConVar(v)) => *v,
                    Some(ValueTy::TyConApp(v, _)) => *v,
                    _ => {
                        let fresh_head = fresh();
                        let id = match fresh_head {
                            ValueTy::Var(v) => v,
                            _ => unreachable!("fresh() yields a variable"),
                        };
                        vars.insert(head.clone(), ValueTy::TyConVar(id));
                        id
                    }
                };
                let vargs: Vec<ValueTy> = args
                    .iter()
                    .map(|a| conv(env, from, class_var, class_var_subst, vars, fresh, a))
                    .collect();
                return ValueTy::TyConApp(id, vargs);
            }
            // One representation for every application: the converter never
            // chooses between "declared" and "builtin" shapes — whether a name
            // is an algebraic data type is a question about the constructor
            // ([`TypeEnv::is_declared_data`]), not a spelling of the type.
            // A synonym HEAD expands first (`type L = List` makes `L Int` mean
            // `List Int`), so the two spellings denote the SAME value type.
            let (head, args) = env.expand_alias_head(head, args.clone());
            let vargs: Vec<ValueTy> = args
                .iter()
                .map(|a| conv(env, from, class_var, class_var_subst, vars, fresh, a))
                .collect();
            // A buffer CHANNEL constructor is the buffer value type — the one
            // representation, carrying the checked element.
            env.ctor_application(&head, vargs)
        }
        crate::ast::TypeExpr::TFunc(args, ret) => {
            let mut ty = conv(env, from, class_var, class_var_subst, vars, fresh, ret);
            for a in args.iter().rev() {
                let arg = conv(env, from, class_var, class_var_subst, vars, fresh, a);
                ty = ValueTy::thunk(arg, ty);
            }
            ty
        }
        crate::ast::TypeExpr::TForall(bound, inner) => {
            // A NESTED forall is a polytype: fresh bound ids from `fresh`, an
            // alpha-renaming overlay in `vars`, and a directly-following class
            // context (whose constraints may name an OUTER binder too) recorded
            // on the polytype. Inner binders shadow outer names of the same
            // spelling (Haskell 2010 scoping).
            let mut inner_vars = vars.clone();
            let mut poly_vars: Vec<(TypeVarId, String)> = Vec::with_capacity(bound.len());
            for name in bound {
                let id = match fresh() {
                    ValueTy::Var(id) | ValueTy::TyConVar(id) => id,
                    other => unreachable!("fresh() yields a variable, got {other:?}"),
                };
                inner_vars.insert(name.clone(), ValueTy::Var(id));
                poly_vars.push((id, name.clone()));
            }
            let (constraints, body_te) = match inner.as_ref() {
                crate::ast::TypeExpr::TConstrained(cs, body) => {
                    let cons = cs
                        .iter()
                        .filter_map(|(class, v)| match inner_vars.get(v) {
                            Some(ValueTy::Var(id)) | Some(ValueTy::TyConVar(id)) => {
                                Some((class.clone(), *id))
                            }
                            Some(ValueTy::TyConApp(id, _)) => Some((class.clone(), *id)),
                            _ => None,
                        })
                        .collect();
                    (cons, body.as_ref())
                }
                other => (Vec::new(), other),
            };
            let body = conv(
                env,
                from,
                class_var,
                class_var_subst,
                &mut inner_vars,
                fresh,
                body_te,
            );
            // Free signature variables first met inside the body must still be
            // shared with the enclosing signature (`a` in `a -> (forall b. a ->
            // b)`); the shadowing binder names themselves stay out of `vars`.
            for (name, ty) in inner_vars.iter() {
                if !bound.iter().any(|b| b == name) && !vars.contains_key(name) {
                    vars.insert(name.clone(), ty.clone());
                }
            }
            ValueTy::Forall(Box::new(PolyTy {
                vars: poly_vars,
                constraints,
                body,
            }))
        }
        crate::ast::TypeExpr::TConstrained(_, inner) => {
            conv(env, from, class_var, class_var_subst, vars, fresh, inner)
        }
        crate::ast::TypeExpr::TUnboxedTuple1(a) => ValueTy::UnboxedTuple1(Box::new(conv(
            env,
            from,
            class_var,
            class_var_subst,
            vars,
            fresh,
            a,
        ))),
        crate::ast::TypeExpr::TUnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(conv(env, from, class_var, class_var_subst, vars, fresh, a)),
            Box::new(conv(env, from, class_var, class_var_subst, vars, fresh, b)),
        ),
        crate::ast::TypeExpr::TUnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(conv(env, from, class_var, class_var_subst, vars, fresh, a)),
            Box::new(conv(env, from, class_var, class_var_subst, vars, fresh, b)),
            Box::new(conv(env, from, class_var, class_var_subst, vars, fresh, c)),
        ),
    }
}

/// The value type a registry-confirmed type name denotes. The name is already
/// known to be a type ([`TypeEnv::type_entry`]); a registry hit that cannot be
/// spelled as a value type degrades to its nominal form rather than panicking.
/// The value type a registry-confirmed name denotes, IN `from`'s SCOPE.
///
/// A type expression belongs to the module whose text holds it (Haskell 2010
/// §5.5.2), so a signature converted on behalf of `from` must ask THERE.
/// MEASURED: the Prelude's own `newtype IO a = IO (State# World -> Tuple2
/// (State# World) a)` collapsed to `Con(Tuple2, [])` when a program declared
/// `data Tuple2 = MyPair Double`, and the Prelude's `(>>=)` then failed with
/// `cannot unify Tuple2 with (State# World, a)`.
fn resolve_type_name(env: &TypeEnv, from: crate::types::ty::ModuleId, name: &str) -> ValueTy {
    env.vty_of_name_in(name, from)
        .unwrap_or_else(|| ValueTy::Con(env.intern(name), env.tycon_owner_in(name, from), vec![]))
}

/// The wrapper's type arguments, recovered from the field type its constructor
/// application determined.
///
/// `newtype Box a = Box a` applied to a `Double` yields `Newtype("Box", [Double])`
/// — the field IS the parameter. A wrapper whose field does not mention a
/// parameter (`newtype N a = MkN Int`) leaves that parameter as its placeholder
/// variable, so the position stays polymorphic and unifies with any use.
/// Replace every PLACEHOLDER id in a declared type shape (`Var(1)`, `Var(2)`,
/// `TyConVar(k)`, and a `TyConApp` head) with a FRESH live inference variable,
/// consistently per original id.
///
/// A declared shape's parameters are placeholders living in the same numeric
/// space as live unification variables, so using the shape's ids directly as an
/// EXPECTED type silently binds unrelated inference state: `IO`'s declared field
/// `World -> Tuple2 World a` carries the placeholder `Var(1)`, and unifying it
/// against an `IO ()` payload pinned the payload to whatever `Var(1)` already
/// meant — the `Unit` vs `Double` failures on every `IO`/`ST`/`STM` bind.
fn freshen_placeholders(
    ty: &ValueTy,
    bindings: &mut HashMap<u32, ValueTy>,
    fresh: &mut dyn FnMut() -> ValueTy,
) -> ValueTy {
    fn fresh_id(
        k: u32,
        bindings: &mut HashMap<u32, ValueTy>,
        fresh: &mut dyn FnMut() -> ValueTy,
    ) -> u32 {
        match bindings.get(&k) {
            Some(ValueTy::Var(f)) | Some(ValueTy::TyConVar(f)) => *f,
            Some(_) => unreachable!("placeholder binding is a fresh var"),
            None => {
                let f = match fresh() {
                    ValueTy::Var(f) | ValueTy::TyConVar(f) => f,
                    other => unreachable!("a fresh variable is a var, got {other:?}"),
                };
                bindings.insert(k, ValueTy::Var(f));
                f
            }
        }
    }
    match ty {
        ValueTy::Var(k) => ValueTy::Var(fresh_id(*k, bindings, fresh)),
        ValueTy::TyConVar(k) => ValueTy::TyConVar(fresh_id(*k, bindings, fresh)),
        ValueTy::TyConApp(f, xs) => ValueTy::TyConApp(
            fresh_id(*f, bindings, fresh),
            xs.iter()
                .map(|x| freshen_placeholders(x, bindings, fresh))
                .collect(),
        ),
        ValueTy::Thunk(a, r) => ValueTy::thunk(
            freshen_placeholders(a, bindings, fresh),
            freshen_placeholders(r, bindings, fresh),
        ),
        ValueTy::Con(n, owner, a) => ValueTy::Con(
            n.clone(),
            *owner,
            a.iter()
                .map(|x| freshen_placeholders(x, bindings, fresh))
                .collect(),
        ),
        ValueTy::Forall(p) => {
            // Bound ids are the polytype's own, not the shape's placeholders.
            ValueTy::Forall(Box::new(PolyTy {
                vars: p.vars.clone(),
                constraints: p.constraints.clone(),
                body: freshen_placeholders(&p.body, bindings, fresh),
            }))
        }
        ValueTy::UnboxedTuple1(a) => {
            ValueTy::UnboxedTuple1(Box::new(freshen_placeholders(a, bindings, fresh)))
        }
        ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(freshen_placeholders(a, bindings, fresh)),
            Box::new(freshen_placeholders(b, bindings, fresh)),
        ),
        ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(freshen_placeholders(a, bindings, fresh)),
            Box::new(freshen_placeholders(b, bindings, fresh)),
            Box::new(freshen_placeholders(c, bindings, fresh)),
        ),
        other => other.clone(),
    }
}

fn wrapper_args_from_field(env: &TypeEnv, name: &str, field: &ValueTy) -> Vec<ValueTy> {
    let Some(info) = env.newtype_info(name) else {
        return Vec::new();
    };
    // Rebuild the field with each parameter as a distinguishable probe, then
    // read each probe's position back out of the resolved type.
    let probes: Vec<ValueTy> = (0..info.tyvars.len())
        .map(|i| ValueTy::Var(u32::MAX - i as u32))
        .collect();
    let probed = env
        .newtype_field_vty_with(name, &probes)
        .unwrap_or_else(|| field.clone());
    let mut out: Vec<ValueTy> = Vec::with_capacity(info.tyvars.len());
    for (i, _) in info.tyvars.iter().enumerate() {
        let probe = u32::MAX - i as u32;
        out.push(
            field_at_var(&probed, field, probe).unwrap_or_else(|| ValueTy::Var((i + 1) as u32)),
        );
    }
    out
}

/// Read the sub-type standing where `probe` sits in `probed`, taking the same
/// position from `concrete`. `None` when the probe does not occur (the
/// parameter is phantom) or the shapes disagree.
fn field_at_var(probed: &ValueTy, concrete: &ValueTy, probe: u32) -> Option<ValueTy> {
    match (probed, concrete) {
        (ValueTy::Var(v), other) if *v == probe => Some(other.clone()),
        (ValueTy::Con(_, _, pa), ValueTy::Con(_, _, ca))
        | (ValueTy::Con(_, _, pa), ValueTy::Con(_, _, ca))
            if pa.len() == ca.len() =>
        {
            pa.iter()
                .zip(ca.iter())
                .find_map(|(p, c)| field_at_var(p, c, probe))
        }
        (ValueTy::Thunk(pa, pr), ValueTy::Thunk(ca, cr)) => {
            field_at_var(pa, ca, probe).or_else(|| field_at_var(pr, cr, probe))
        }
        _ => None,
    }
}

/// Prepend a partial instance head's bound args to each container-typed
/// signature param type. `instance (Monad m) => Arrow (Kleisli m)` resolves
/// `a b c` to `Con("Kleisli", [b, c])` (the head `m` is dropped by the
/// signature conversion in [`signature_param_tys_conv`]); this restores it to
/// `Con("Kleisli", [m, b, c])` with the concrete head binding from the call
/// site (`m := Maybe`), so a result-directed SECOND argument (`arr g` in
/// `compose (arr f) (arr g)`) resolves `return` by the concrete monad.
pub(crate) fn prepend_instance_head_args(
    env: &TypeEnv,
    from: ModuleId,
    class_name: &str,
    param_tys: &mut [ValueTy],
    ctor: &str,
    head_bindings: &[HashMap<String, ValueTy>],
    mut fresh: impl FnMut() -> ValueTy,
) {
    let head_args = env
        .instance_of(class_name, ctor, from)
        .map(|i| i.head_args.clone())
        .unwrap_or_default();
    if head_args.is_empty() {
        return;
    }
    let head_values: Vec<ValueTy> = head_args
        .iter()
        .map(|hv| {
            // Lexical search from the innermost frame outward — the same rule
            // `Ctx::head_arg` applies, so a caller passing `&ctx.type_var_bindings`
            // sees what the body sees.
            head_bindings
                .iter()
                .rev()
                .find_map(|frame| frame.get(hv))
                .cloned()
                .unwrap_or_else(&mut fresh)
        })
        .collect();
    // THE ARITY IN THE INSTANCE'S SCOPE. `type_ctor_arity` asks the whole
    // compilation, so it can answer a DIFFERENT declaration of one spelling —
    // measured: `data Tuple2 = MyPair Double` gave the Prelude's own `Monad IO`
    // body arity 0, so `partial` was false and the occurrence kept
    // `Con(Tuple2, [])`.
    let ctor_arity = env.type_ctor_arity_in(ctor, from);
    for t in param_tys.iter_mut() {
        prepend_head_args_into_class_var(env, t, ctor, ctor_arity, &head_values);
    }
}

/// Push an instance's own context onto the GIVEN stack, returning the stack to
/// restore afterwards.
///
/// Haskell 2010 §4.3.2: an instance BODY is typed in the instance's context, so
/// `instance (Monad m) => Arrow (Kleisli m)` may call `return` inside its bodies
/// and have `m b` resolve against that dictionary rather than demanding a
/// concrete container.
///
/// The witness id is the one the head binding gave the head variable — `m` may
/// still be a live variable (`Var(14)`) when the instance is used before its
/// container is concrete, and `m b` is then `TyConApp(14, [b])`, which mentions
/// it. A head variable bound to nothing is skipped: there is no id to witness.
///
/// The caller restores `ctx.given` to the returned value afterwards.
fn set_instance_given(ctx: &mut Ctx, class: &str, ctor: &str) -> Vec<GivenVar> {
    let saved = ctx.given.clone();
    let constraints = instance_constraints(&ctx.env, ctx.module, class, ctor);
    for (cclass, cvar) in constraints {
        let Some(bound) = ctx.head_arg(&cvar).cloned() else {
            continue;
        };
        // The bound is the type the instance head binds to this parameter, and
        // it is a CONCRETE COMPONENT once the container is known —
        // `instance (Ix a, Ix b) => Ix (Tuple2 a b)` at `Tuple2 (Tuple2 V4 V5)
        // (Tuple2 V8 V9)` binds `a := Tuple2 V4 V5`. Accepting only a bare
        // `Var` dropped those, so the body had no given for `Ix a`/`Ix b` and
        // re-selected its own instance with the whole container substituted for
        // the class variable: the parameter then demanded one more level of
        // nesting at every call, which never terminates (measured: the
        // `rangeSize` equation of the Prelude's tuple instance).
        let resolved = ctx.subst.resolve_value(&bound);

        let id = match &resolved {
            ValueTy::Var(v) | ValueTy::TyConVar(v) | ValueTy::TyConApp(v, _) => Some(*v),
            _ => None,
        };
        ctx.given.push(GivenVar {
            class: cclass,
            name: cvar,
            ty: resolved,
            id,
        });
    }
    saved
}

/// The ONE place an instance's method body is inlined.
///
/// Every way of reaching a method — an applied call, a bare reference, a
/// result-directed method under an expected type, a constructor-class method
/// selected by its container — ends with the same act: type the INSTANCE BODY in
/// place of the call. That act has six parts, and each used to be copy-pasted at
/// its call site (five sites, drifting apart until one-arm-at-a-time fixes had
/// to be applied to each):
///
/// 1. bind the instance's HEAD arguments to the container that selected it
///    (`Kleisli Maybe …` → `m := Maybe`);
/// 2. take the recursion guard for `(class, type, method)` — it fires only on
///    BODY re-entry, never on an argument that legally inlines another method;
/// 3. bind the method's parameters with the head arguments restored into their
///    types (`m b` → `Maybe b` once the call site made `m` concrete);
/// 4. push the instance's OWN context onto the GIVEN stack (Haskell 2010
///    §4.3.2) so a result-directed method inside the body resolves against the
///    instance's dictionary;
/// 5. type the body against the caller's expected type;
/// 6. restore every scratch value, the guard included.
///
/// A caller supplies only what is genuinely its own: WHICH instance was
/// selected, the argument value types it already inferred, and the expected
/// type — see [`InlineCall`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum ParamBindings {
    Signature,
    Arguments,
}

struct InlineCall<'a> {
    /// The class declaring the method (`Monad`, `Arrow`).
    class_name: &'a str,
    /// The instance KEY that was selected (`Kleisli`, `Int`, `FixedBuffer`) —
    /// the key `resolve_method` is asked for, not the full applied type.
    ty_name: &'a str,
    /// The type that SELECTED the instance, used to bind head arguments
    /// (`Kleisli Maybe Double Double`). `None` for an arity-0 instance, which is
    /// selected by its type NAME and has no head arguments.
    container: Option<&'a ValueTy>,
    method: &'a str,
    class_var: &'a str,
    /// How the class variable is spelled in the instance's method types. A
    /// constructor class substitutes the HEAD (`Kleisli`); an arity-0 class
    /// whose variable is a whole type substitutes that TYPE (`Double`,
    /// `List ?a`), which is what a selector-driven dispatch already computed.
    cv_subst: ClassVarSubst,
    sig: &'a crate::ast::TypeExpr,
    /// The instance body, from `resolve_method` or the class default.
    body: &'a Expr,
    /// The body's formal parameter names, in order.
    params: &'a [String],
    /// The call-site value type of each supplied argument, typed against its
    /// parameter. Empty for a bare reference.
    arg_vtys: &'a [ValueTy],
    /// Where the body's parameter bindings come from.
    ///
    /// [`ParamBindings::Signature`] binds the signature's parameter types (with
    /// the instance's head arguments restored) and then unifies the argument
    /// types into them — the applied-call shape, where the parameter type is the
    /// authority.
    ///
    /// [`ParamBindings::Arguments`] binds the types the caller INFERRED for the
    /// arguments — the arity-0 shape, where a nullary argument (`mempty`)
    /// contributes a concrete `List ?a` the signature cannot name.
    param_bindings: ParamBindings,
    /// The expected type of the body.
    body_expected: Option<ValueTy>,
    span: Span,
}

/// A container type's ARGUMENT list, as the text that distinguishes one
/// inlining of an instance from another.
///
/// `Tuple2 Int Int` → `_ _`; a type with no arguments yields the empty string.
/// Only the SHAPE matters: the head name is already in the key.
///
/// Variables are spelled WITHOUT their identity on purpose. A `Var` id is fresh
/// per inference step, so including it made every recursion level of a
/// polymorphic instance look like a DIFFERENT inlining: measured on
/// `instance (IX a, IX b) => IX (Tuple2 a b) where ix p = ix (1, 2)`, the
/// guard saw `Tuple2 [Var(8), Var(9)]`, then `[Var(13), Var(14)]`, then
/// `[Var(18), Var(19)]` … and never matched, so the body inlined forever and
/// the process died with a stack overflow. The instance's identity is its
/// CONCRETE arguments; a variable argument is the same "unknown" at every level,
/// which is exactly what the guard needs to see to stop.
/// [`type_key_spelling`] with VARIABLE IDS KEPT.
///
/// The recursion guard must tell "the same instance re-entered" from "a different
/// inlining of it". `type_key_spelling` erases every variable id to `(_)` — a
/// DISPLAY choice — which made the unannotated `Ix` pair call spell
/// `Tuple2 (_)(_)` at BOTH levels of a legitimate two-step unfolding, so the
/// instance body's own call was refused as a re-entry (measured: `index ((0, 2)) 1`
/// → `recursive typeclass method \`index\``). An unresolved variable at dispatch
/// is the ordinary mid-inference state (Haskell 2010 §4.3.4): its identity is
/// real information.
fn type_key_identity(env: &crate::types::ty::TypeEnv, t: &ValueTy) -> String {
    match t {
        ValueTy::Con(_, _, args) | ValueTy::TyConApp(_, args) => {
            let mut out = String::new();
            for a in args {
                out.push('(');
                out.push_str(&type_shape_with_ids(env, a, 0));
                out.push(')');
            }
            out
        }
        _ => String::new(),
    }
}

fn type_shape_with_ids(env: &crate::types::ty::TypeEnv, t: &ValueTy, depth: usize) -> String {
    if depth > 8 {
        return "…".to_string();
    }
    match t {
        ValueTy::Var(v) | ValueTy::TyConVar(v) => format!("v{v}"),
        ValueTy::TyConApp(f, args) => {
            let mut out = format!("f{f}");
            for a in args {
                out.push_str(&format!("({})", type_shape_with_ids(env, a, depth + 1)));
            }
            out
        }
        ValueTy::Con(n, _, args) => {
            let mut out = n.as_str(env);
            for a in args {
                out.push_str(&format!("({})", type_shape_with_ids(env, a, depth + 1)));
            }
            out
        }
        ValueTy::Thunk(a, r) => format!(
            "({}->{})",
            type_shape_with_ids(env, a, depth + 1),
            type_shape_with_ids(env, r, depth + 1)
        ),
        ValueTy::Prim(n) => format!("{}#", n.as_str(env)),

        ValueTy::Dict(c) => format!("Dict {}", c.as_str(env)),
        other => format!("{other:?}"),
    }
}

fn type_key_spelling(env: &crate::types::ty::TypeEnv, t: &ValueTy) -> String {
    match t {
        ValueTy::Con(_, _, args) | ValueTy::TyConApp(_, args) => {
            let mut out = String::new();
            for a in args {
                out.push('(');
                out.push_str(&type_shape(env, a, 0));
                out.push(')');
            }
            out
        }
        _ => String::new(),
    }
}

/// A type's SHAPE: constructors by name, every variable id ERASED.
///
/// An id is fresh per inference step, so it cannot appear in an identity that
/// must stay stable across recursion levels. `depth` bounds the walk: a value
/// type nest deeper than this is treated as an opaque "unknown", which only
/// makes the identity COARSER (safe for a recursion guard).
fn type_shape(env: &crate::types::ty::TypeEnv, t: &ValueTy, depth: usize) -> String {
    if depth > 8 {
        return "…".to_string();
    }
    match t {
        ValueTy::Con(n, _, args) => {
            let mut out = n.as_str(env);
            for a in args {
                out.push(' ');
                out.push('(');
                out.push_str(&type_shape(env, a, depth + 1));
                out.push(')');
            }
            out
        }
        ValueTy::Var(_) | ValueTy::TyConVar(_) => "_".to_string(),
        ValueTy::TyConApp(n, args) => {
            let mut out = format!("{n}");
            for a in args {
                out.push(' ');
                out.push('(');
                out.push_str(&type_shape(env, a, depth + 1));
                out.push(')');
            }
            out
        }
        // `Int`/`Double` take the `Con` arm above, which spells them by name.
        ValueTy::Dict(_) => "Dict".to_string(),
        other => format!("{other:?}").chars().take(24).collect(),
    }
}

/// Resolve the dictionary a METHOD call selects, by TYPING the instance body
/// under the call's own types.
///
/// This is the entry lowering asks for. It exists because the two passes are
/// split by a snapshot that cannot answer this question: a body written in
/// another module is lowered, not typed, so the types its free calls need were
/// never computed — measured, `ixmap`'s `a ! f ix` reported "cannot resolve
/// method `inRange` of `Ix`: the argument type is not concrete" from a program
/// that imported `Data.Array`, while the SAME expression with its index
/// annotated `:: Int` compiled.
///
/// The work is [`inline_instance_body`]'s, unchanged: bind the head arguments
/// from `selector`, push the instance's context as a GIVEN, bind the method's
/// parameters to `arg_vtys`, and type the body against `expected`. Nothing here
/// is a second typing rule — a second rule is what the two passes already
/// disagree about.
///
/// Returns the dictionary selector the body's own typing chose for `method`.
pub(crate) fn dispatch_by_typing_body(
    env: &TypeEnv,
    from: ModuleId,
    mode: Mode,
    call: BodyTyping<'_>,
) -> Result<
    (
        ValueTy,
        Vec<((usize, usize), ValueTy)>,
        Vec<crate::types::infer::DictSelection>,
    ),
    CompileError,
> {
    let BodyTyping {
        class_name,
        ty_name,
        method,
        cv_subst,
        arg_vtys,
        expected,
        container,
        call_site,
    } = call;
    // NOTHING HERE DECIDES WHAT THE CALL MEANS. The class, the instance and the
    // class variable's substitution all come from whoever already selected this
    // instance — the same values `infer_apply` hands `inline_instance_body`. A
    // body-typing entry that re-derived them from the arguments would be a
    // SECOND selection rule, and the two rules are what these two passes
    // disagree about today.
    let (class_var, sig) = {
        let info = env
            .class_owner_of(class_name)
            .map(|(i, _)| i)
            .ok_or_else(|| CompileError::Type {
                msg: format!("class `{class_name}` is not declared"),
                span: Span::new(0, 0),
            })?;
        let class_var = info.var.clone();
        let sig = info
            .methods
            .iter()
            .find(|(m, _)| m == method)
            .map(|(_, s)| s.clone())
            .ok_or_else(|| CompileError::Type {
                msg: format!("class `{class_name}` declares no method `{method}`"),
                span: Span::new(0, 0),
            })?;
        (class_var, sig)
    };
    let (_, params, body) =
        env.resolve_method(method, ty_name, from)
            .ok_or_else(|| CompileError::Type {
                msg: format!("no instance of `{class_name}` for type `{ty_name}`"),
                span: Span::new(0, 0),
            })?;
    let _ = selection_evidence(env, &cv_subst);
    // `Ctx::for_module` shares the environment (`Rc`), so this costs a count
    // bump rather than a copy of six symbol tables — which is what makes a
    // per-body request affordable at all.
    //
    // THE CONTEXT IS THE TEXT'S. The body's free NAMES resolve in the module
    // that WROTE it (§5.5.2) — `Tuple2`'s constructor `(,)` must be found in
    // `Data.Ix`'s scope, not in whatever module happens to call it. Making the
    // context the call site's broke exactly that: measured as
    // ``unknown constructor `(,)` for `Idx` ``.
    //
    // The RECORD it produces still belongs to the CALLER, and that is handled by
    // RETURNING it (see below) rather than by typing in the caller's scope.
    let mut ctx = Ctx::for_module(std::rc::Rc::new(env.clone()), from, mode, &[], 0);
    ctx.in_instance_body = true;
    // THE INSTANCE IS ALREADY CHOSEN, so the SCOPES it was chosen in are what
    // its context is asked of: the body's own module and the CALL SITE's. Both
    // are explicit; nothing is inferred from a boolean, and a nested request
    // inherits them (§4.3.2 — selection is global, the caller's types may be
    // declared anywhere).
    ctx.ctx_scopes = vec![call_site, ctx.module];
    let outcome = inline_instance_body(
        &mut ctx,
        InlineCall {
            class_name,
            ty_name,
            container: Some(&container),
            method,
            class_var: &class_var,
            cv_subst,
            sig: &sig,
            body: &body,
            params: &params,
            arg_vtys,
            param_bindings: ParamBindings::Arguments,
            body_expected: expected,
            span: body.span(),
        },
    );
    // THE RECORD IS THE POINT OF THIS REQUEST.
    //
    // Typing the body is how its nested calls get resolved, and the ANSWER the
    // caller needs is the span-keyed types it produced — lowering reads them to
    // answer "what type is this subexpression" for the body it spliced in. The
    // context above is the CALL SITE's for exactly this reason, but a `Ctx` is
    // per-request and `env` is read-only here, so the record is RETURNED and the
    // caller keeps it: measured, without this the index of a user `Ix` instance
    // fell back to `Double`.
    //
    // Only fully-resolved entries travel — a variable that was never solved
    // names nothing to the caller.
    let record: Vec<((usize, usize), ValueTy)> = ctx
        .value_tys
        .iter()
        .filter_map(|(span, ty)| {
            let resolved = ctx.subst.resolve_value(ty);
            (!contains_unresolved(&resolved, &ctx.subst)).then_some((*span, resolved))
        })
        .collect();
    // THE DICTIONARY SELECTIONS GO WITH THEM, and they are what LOWERING asks
    // FIRST.
    //
    // `value_tys` is lowering's fallback ("what type is this span"); the
    // decision of WHICH INSTANCE a call inside the body means is
    // `dict_selections`, keyed by the same span, and lowering reads it before it
    // ever consults a type (`recorded_selection` → `Self::value_ty_at`). Typing
    // the body makes those decisions — `Ix` at `a := Idx`, `Ix` at `a := Idx`
    // again for the nested `rangeSize` — and they were dropped with the context.
    // Measured: the program's own selections (`234`, `243`) are recorded, the
    // body's (`4536`) are not, so lowering re-derived the nested call from a
    // type it had to guess.
    //
    // This is the mechanism rill already has: an instance is chosen where its
    // type is concrete, and the CHOICE travels as data. Nothing here invents a
    // second one.
    let selections: Vec<crate::types::infer::DictSelection> = ctx.dict_selections.clone();
    outcome.map(|ty| (ty, record, selections))
}

pub(crate) struct BodyTyping<'a> {
    /// The class declaring the method.
    pub class_name: &'a str,
    /// The instance KEY that was selected (`Int`, `Tuple2`).
    pub ty_name: &'a str,
    pub method: &'a str,
    /// How the class variable was solved at the call site.
    pub cv_subst: ClassVarSubst,
    /// The call-site type of each argument, in order.
    pub arg_vtys: &'a [ValueTy],
    /// The expected type of the body.
    pub expected: Option<ValueTy>,
    /// The type the CALL selects the instance with (its selector argument).
    ///
    /// NOT the same as `cv_subst`: for an arity-0 class the substitution solves
    /// the class VARIABLE (`i := Idx`), while the instance head is bound from the
    /// applied type the argument actually has (`Tuple2 Idx Idx` → `a := Idx,
    /// b := Idx`). Passing the solved variable here made `bind_constraint_instance`
    /// look for head argument `a` in a type that has none — measured as
    /// "head argument `a` of `Tuple2` is not concrete at the call site".
    pub container: ValueTy,
    /// The module the CALL was written in.
    ///
    /// The instance's CONTEXT is discharged against this scope as well as the
    /// body's own (§4.3.2: selection is global, so the caller's types may be
    /// declared anywhere). Without it a body written in `Data.Ix` could not see
    /// an `Ix` instance the PROGRAM declares — measured, and it is the only
    /// reason this is not simply the body's module.
    pub call_site: ModuleId,
}

/// `(1::Integer) + 2` the same way once the typed `Eq`/`Ord` bodies landed.
macro_rules! guarded_inline {
    ($ctx:expr, $key:expr, $e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => {
                $ctx.method_lifting.remove(&$key);
                return Err(e);
            }
        }
    };
}

fn inline_instance_body(ctx: &mut Ctx, call: InlineCall<'_>) -> Result<ValueTy, CompileError> {
    let InlineCall {
        class_name,
        ty_name,
        container,
        method,
        class_var,
        cv_subst,
        sig,
        body,
        params,
        arg_vtys,
        param_bindings,
        body_expected,
        span,
    } = call;
    // 1. Head arguments from the container that selected this instance. An
    // arity-0 instance is selected by its type NAME and has no container, so
    // there is nothing to bind (and `bind_constraint_instance` would reject the
    // absent head).
    if let Some(container) = container {
        let br = bind_constraint_instance(ctx, class_name, ty_name, container, span);
        br?;
        // `instance (Ix a, Ix b) => Ix (Tuple2 a b)` discharges its context by
        // asking the BODY's nested `Ix a` / `Ix b` calls. The head binding is
        // only useful if `a` and `b` are DISTINCT, so they must be the instance
        // head's OWN parameters — never the container's components re-used as if
        // they were the parameters.
        //
        // MEASURED (`index ((0,2),(1,3)) (1,2)`): level 1 bound
        // `a := Tuple2 V7 V8`, `b := Tuple2 V11 V12`, and level 2 arrived with
        // `container = Tuple2 V8 V12` — the INNER components — so the body's
        // `Ix a` was discharged against `V8` while the given stack still held
        // `Ix` for the OUTER `Tuple2`. The nested `index ((lo1,hi1)) i1` then
        // re-selected THIS instance, and each level cost fresh variables until
        // the stack overflowed.
    }
    // 2. Recursion guard on BODY re-entry only.
    //
    // The key carries the INSTANCE ARGUMENTS, not just the head name: an
    // instance's body is inlined per call site, so `Show (Tuple2 a b)` at
    // `Tuple2 Int Int` and at `Tuple2 (Tuple2 Int Int) (Tuple2 Int Int)` are
    // DIFFERENT inlinings of the same instance. Keyed by the head alone they
    // collided, and the second one was refused as "recursive" — measured:
    // `show ((1,2),(3,4))` reported `recursive typeclass method \`show\` for type
    // \`Tuple2\`` while GHC answers `"((1,2),(3,4))"`. The guard still catches a
    // genuinely cyclic instance, because that one re-enters at the SAME
    // arguments.
    // The container is RESOLVED through the current substitution before it is
    // spelled: a call site's type is often still a variable chain here
    // (`index ((0, 2)) 1` arrives as `Tuple2 Var Var` and only becomes
    // `Tuple2 Int Int` once the literals' `Num` constraints are solved). Without
    // resolving, every call site of a recursive instance spells the same
    // `Tuple2 (_)(_)`, the guard matches the instance's OWN inner call, and a
    // legal program is refused as "recursive" — measured: `index ((0, 2)) 1`
    // reported `recursive typeclass method \`index\` for type \`Tuple2\``.
    // The instance's identity, sharpest source first:
    //
    // 1. `cv_subst` carries the type the class variable was SOLVED to at this
    //    site. That is the instance's own type even when the container is still
    //    a variable chain (`index ((0, 2)) 1` arrives with `Tuple2 Var Var`, but
    //    `cv_subst` says `Tuple2 Int Int` once the literals are Num-solved).
    // 2. the resolved container,
    // 3. the raw container.
    //
    // Reading only the container made every call site of the recursive instance
    // spell `Tuple2 (_)(_)`, including the instance's OWN inner call, so a legal
    // program was refused as "recursive" — measured on `index ((0, 2)) 1`.
    let identity = {
        let from_cv = match &cv_subst {
            ClassVarSubst::Ty(t) => Some(ctx.subst.resolve_value(t)),
            _ => None,
        };
        let resolved_container = container.map(|c| ctx.subst.resolve_value(c));
        from_cv
            .as_ref()
            .or(resolved_container.as_ref())
            .map(|c| type_key_identity(&ctx.env, c))
            .unwrap_or_default()
    };
    let key = (
        class_name.to_string(),
        format!("{} {identity}", ty_name),
        method.to_string(),
    );
    if ctx.method_lifting.contains(&key) {
        // A RE-ENTRY AT THE SAME INSTANCE IS LEGAL RECURSION, not a cycle.
        //
        // `instance Eq a => Eq [a]` (§6.1.3) compares the tails: its body ends
        // in `b == qb` with `b, qb :: [a]` — the SAME instance, one level down.
        // GHC accepts that (measured: `[1] == [1]` is `True`), because it types
        // an instance body ONCE and resolves the recursive call against the
        // method's SIGNATURE; it never pastes the body into itself.
        //
        // This used to answer `Err`, which made every recursive instance
        // unusable — `Eq [a]`, `Ord [a]`, `Show [a]` are all built this way, so
        // `[1.0] == [1.0]` and `"ab" == "ac"` did not type at all.
        //
        // The signature is the answer: the method's declared result, with the
        // class variable substituted and this inlining's head arguments
        // restored. The instance for the recursive call is selected where the
        // type is CONCRETE (that is why `method_dispatch_key` defers instead of
        // guessing), and the dictionary planner builds it there.
        //
        // An INFINITE cycle is still caught, by a different judgement: a body
        // that re-enters WITHOUT consuming anything never reaches a concrete
        // type, so the residual it leaves is never discharged and stage 3
        // reports it. Measured on GHC: `instance S Double where s x = s x` is
        // `Ambiguous type variable`, not a hang.
        let mut head_tys = signature_param_tys(ctx, class_var, &cv_subst, sig);
        prepend_instance_head_args(
            &ctx.env,
            ctx.module,
            class_name,
            &mut head_tys,
            ty_name,
            &ctx.type_var_bindings,
            || ValueTy::Var(ctx.bump()),
        );
        let (_, ret) = signature_param_and_result_tys_conv(
            &ctx.env,
            ctx.module,
            class_var,
            &cv_subst,
            sig,
            || ValueTy::Var(ctx.bump()),
        );
        return Ok(ret.unwrap_or_else(|| ctx.fresh_vty()));
    }
    ctx.method_lifting.insert(key.clone());
    // A FRAME of its own for this inlining's head bindings. `bind_constraint_instance`
    // above ran BEFORE the push, so its bindings landed in the ENCLOSING frame —
    // which is right: they are the container's, and this body inherits them
    // lexically. Everything the body itself binds goes into its own frame and
    // dies with it, so two inlinings at the same nesting level (or a nested one
    // sharing a name like `a`/`s`) can no longer overwrite each other.
    ctx.push_head_bindings();

    let saved_locals = ctx.locals.clone();
    // The instance body's OWN bindings (`let p = …`, `let q = …`) are LOCAL to
    // this inline. Without this save/restore they stay in `ctx.decls` after the
    // body is typed, so a LATER declaration of the same name in the calling
    // module reports `duplicate definition` — measured: `p = 1.0; main = do { …
    // }` failed with `duplicate definition \`p\`` because `Monad IO`'s `(>>=)`
    // body binds `let p = …`. GHC 9.10.3 accepts that program; the two `p`s are
    // in different scopes (the Prelude module's method body vs `Main`).
    //
    // This is the SCOPE half of "the Prelude is just a module": its bodies are
    // typed like any others, which is only sound if their locals die with them.
    // 3. Method parameters, with the instance's head arguments restored.
    let mut param_tys = signature_param_tys(ctx, class_var, &cv_subst, sig);
    prepend_instance_head_args(
        &ctx.env,
        ctx.module,
        class_name,
        &mut param_tys,
        ty_name,
        &ctx.type_var_bindings,
        || ValueTy::Var(ctx.bump()),
    );
    for (i, p) in params.iter().enumerate() {
        let ty = match param_bindings {
            // The caller's INFERRED argument type is more specific than the
            // signature's (`return ()` gives `Void` where the signature says
            // `a`), so it is preferred — but it must be UNIFIED with the
            // signature type, never substituted for it.
            //
            // MEASURED (`index ((0,2),(1,3)) (1,2)`, `Ix (Tuple2 a b)`): the
            // nested call's argument arrived as `Tuple2 V8 V12` — its halves
            // taken from DIFFERENT axes of the bounds — and, taking the argument
            // type verbatim, the body's `(hi1, hi2)` pattern was bound against
            // that mismatched pair. `hi1` then held `V12` instead of `a`, so the
            // next `index ((lo1,hi1)) i1` was dispatched at `Ix (Tuple2 V8 V12)`
            // while the given stack held `Ix` for the OUTER pair: no witness
            // matched, the same instance was re-selected, and the stack
            // overflowed. Unifying the two makes the argument type agree with
            // the signature, which is what GHC's application rule does.
            ParamBindings::Arguments => {
                let arg = arg_vtys.get(i).cloned();
                let sig_ty = param_tys.get(i).cloned();
                match (arg, sig_ty) {
                    (Some(a), Some(pt)) => {
                        guarded_inline!(
                            ctx,
                            key,
                            unify_value(&ctx.env, &a, &pt, &mut ctx.subst, span)
                        );
                        // THE PARAMETER IS THE AUTHORITY, not the argument.
                        //
                        // The comment above states the rule and this line broke
                        // it: after unifying the two, the argument was handed
                        // back, and the argument is the COARSER of the pair
                        // whenever the signature solved something it did not.
                        // Measured inside `Ix (Tuple2 a b)`'s `rangeSize`: the
                        // parameter had been restored to `Tuple2 Idx Idx` from
                        // the instance head, while the call-site argument was
                        // `Tuple2 Var(310) Var(310)` — so `b` was bound to the
                        // variables, `case b of` saw `Tuple2 Var Var`, and the
                        // body's own `rangeSize ((lo1, hi1))` was dispatched at
                        // an index type nobody could name.
                        //
                        // Unification has already made them equal where it
                        // could; where it could not, the signature's answer is
                        // the one the instance was SELECTED for.
                        pt
                    }
                    (Some(a), None) => a,
                    (None, Some(pt)) => pt,
                    (None, None) => ctx.fresh_vty(),
                }
            }
            ParamBindings::Signature => {
                param_tys.get(i).cloned().unwrap_or_else(|| ctx.fresh_vty())
            }
        };
        ctx.locals.insert(p.clone(), ArrowTy::value_channel(ty));
    }
    // The ARGUMENT's own value type refines the parameter binding.
    //
    // NOT redundant with the caller's `apply_args_curried`, which was measured
    // (removing this loop breaks 8 tests, all `ST`/`IO`): that path unifies the
    // argument against the SIGNATURE's parameter while leaving it abstract, and
    // `infer_method_value_vty_expected` returns the argument's OWN type. For
    // `return ()` the signature says `a` and the argument says `Void`; the body's
    // result is `m a`, so without this unification `IO (Var)` is produced where
    // the program means `IO ()`.

    if param_bindings == ParamBindings::Signature {
        for (i, av) in arg_vtys.iter().enumerate() {
            if let Some(p) = params.get(i) {
                if let Some(bound) = ctx.locals.get(p).cloned() {
                    guarded_inline!(
                        ctx,
                        key,
                        unify_value(&ctx.env, av, &bound.vty, &mut ctx.subst, span)
                    );
                }
            }
        }
    }
    // 4. The instance's own context, as a GIVEN (Haskell 2010 §4.3.2).
    //
    // THE INSTANCE IS SELECTED, by definition — this function exists to type a
    // body the caller already chose. The SCOPES that selection happened in are
    // therefore what its context is asked of, and they are inherited so a
    // NESTED request keeps them: `Ix (Tuple2 a b)`'s `rangeSize` recurses into
    // `rangeSize ((lo1, hi1))`, whose context is again `Ix`, now at the caller's
    // component types. Discharging that against the import graph of the module
    // that wrote the TEXT cannot work — that module need not see an instance the
    // program declared (§4.3.2 makes selection global).
    let saved_scopes = ctx.ctx_scopes.clone();
    if !saved_scopes.contains(&ctx.module) {
        ctx.ctx_scopes.push(ctx.module);
    }
    let saved_given = set_instance_given(ctx, class_name, ty_name);
    // 5. Type the body. This IS an instance body (its context comes from the
    // instance head, not a definition signature), so the §4.1.3 signature
    // check does not apply here.
    let saved_in_instance = ctx.in_instance_body;
    ctx.in_instance_body = true;
    // The body IS its leading λ-nest (Haskell 2010 §4.4.3.1), and step 3 above
    // has already bound every one of those parameters as a local — so the λs are
    // peeled before typing. Typing the nest itself would bind each parameter a
    // SECOND time, inside the lambda, and the two bindings then disagree about
    // the type: measured as `cannot unify value type (ST a b) -> (b -> ST c d) ->
    // ST e d with ST a b` on the Prelude's `ST` bodies.
    // The body IS its leading λ-nest (Haskell 2010 §4.4.3.1) and step 3 has
    // already bound those parameters as locals, so the nest is peeled before
    // typing: typing it would bind each parameter a SECOND time inside the λ,
    // and the two bindings disagree about the type (measured: `cannot unify
    // value type (ST a b) -> (b -> ST c d) -> ST e d with ST a b`).
    let (peeled, inner) = crate::types::ty::peel_lambda_nest(params.len(), body);
    debug_assert_eq!(
        peeled.len(),
        params.len(),
        "the equation's parameters ARE its body's leading λ-nest"
    );
    // A DEMAND MADE INSIDE THE BODY BELONGS TO THE BODY, NOT TO THE CALLER.
    //
    // An instance's body is typed here, in the CALLER's context, and its own
    // constraints (`Ix a`, `Ix b`) are abstract BY CONSTRUCTION: their
    // components are the instance head's parameters, which only a call site can
    // bind. Letting those demands escape mixed them with the caller's and buried
    // it — measured on a program whose `!` sits inside a `do` block: the 64
    // demands the compiler modules' bodies contributed arrived last and displaced
    // the program's own four, so `plan` built nothing for its `Ix`.
    //
    // The body's demands are RESOLVED HERE, in the frame that made them.
    //
    // Taking them was the right SCOPE and the wrong ENDING: they were taken and
    // then thrown away, on the theory that "the variables are gone with the
    // frame". They are not — the frame is still alive at this point, and the
    // head bindings that make a component nameable are exactly the ones this
    // frame holds. Throwing them away is why a body's nested `rangeSize` had no
    // recorded selection while the program's own calls did (measured: `Ix`'s
    // body recorded nothing, so lowering re-derived the instance from a guess).
    //
    // So: take them (they must not travel to the caller), resolve them NOW, and
    // put the caller's list back. A demand that resolves becomes a selection —
    // the same data the program's own calls produce.
    let saved_demands = std::mem::take(&mut ctx.deferred_demands);
    let result = infer_method_value_vty_expected(ctx, inner, "body", body_expected);
    resolve_deferred_demands(ctx);
    ctx.deferred_demands = saved_demands;
    ctx.in_instance_body = saved_in_instance;
    ctx.ctx_scopes = saved_scopes;
    // 6. Restore.
    ctx.given = saved_given;
    ctx.locals = saved_locals;
    ctx.pop_head_bindings();
    ctx.method_lifting.remove(&key);
    result
}

/// The `(class, variable)` context an instance DECLARES: the `Monad m` of
/// `instance (Monad m) => Arrow (Kleisli m)`.
///
/// Haskell 2010 §4.3.2: an instance's bodies are typed in the instance's own
/// context, so each declared constraint is a GIVEN inside them. Empty for an
/// ordinary monomorphic instance.
fn instance_constraints(
    env: &TypeEnv,
    from: ModuleId,
    class: &str,
    ctor: &str,
) -> Vec<(String, String)> {
    env.instance_of(class, ctor, from)
        .map(|i| i.constraints.clone())
        .unwrap_or_default()
}

/// Restore an instance's bound head args at every occurrence of the container
/// INSIDE `t` — not only at the top level.
///
/// The signature conversion drops the head (`m a` for `instance Monad (ST s)`
/// becomes `Con("ST", [a])`), and the class var can sit under a FUNCTION type
/// (`bind: m a -> (a -> m b) -> m b`: the second parameter's `m b` is inside a
/// `Thunk`). Restoring only the top level left the callback's return type one
/// argument short, so a body whose own computation was the full `ST s e`
/// failed to unify with it.
fn prepend_head_args_into_class_var(
    env: &TypeEnv,
    t: &mut ValueTy,
    ctor: &str,
    ctor_arity: Option<usize>,
    head_values: &[ValueTy],
) {
    match t {
        ValueTy::Con(c, c_owner, args) if c.is(env, ctor) => {
            // Only a PARTIAL application of the constructor is the class
            // variable's own form (`m a` in `ST s` is `Con("ST", [a])`, one
            // argument short of `data ST s a`). An occurrence that already has
            // the constructor's full arity is a CONCRETE mention of the type,
            // not the class variable, and prepending to it built an over-applied
            // type: `fromRational : Ratio Integer -> a` at `instance
            // Fractional (Ratio a)` became `Ratio Integer Integer` — the
            // `cannot unify Ratio [Integer] with Ratio [Var, Integer]` shape
            // mismatch that made `fromRational 2.0 :: Ratio Integer` fail
            // (OD-57).
            let partial = ctor_arity.is_some_and(|n| args.len() < n);
            if partial {
                let mut full = head_values.to_vec();
                full.extend(args.clone());
                // The head values themselves may mention the container kind;
                // they are opaque to this repair (they come from the call site).
                *t = ValueTy::Con(c.clone(), *c_owner, full);
            }
        }
        ValueTy::Thunk(arg, ret) => {
            prepend_head_args_into_class_var(env, arg, ctor, ctor_arity, head_values);
            prepend_head_args_into_class_var(env, ret, ctor, ctor_arity, head_values);
        }
        _ => {}
    }
}

/// Whether a signature carries a class context (`C v => T`), looking through an
/// explicit `forall` binder (`forall v. C v => T`).
///
/// Haskell 2010 spells the quantified form `forall v. C v => T`, so the context
/// can sit under the binder. Both definition sites (registration and the eager
/// inference deferral) accept either spelling.
pub(crate) fn is_constrained_sig(sig: &crate::ast::TypeExpr) -> bool {
    sig.is_constrained()
}

/// The class context of a definition's signature, when it carries one
/// (`mk :: Ix i => …`, or `forall i. Ix i => …`). The returned node is the
/// `TConstrained` itself — [`sig_constraints`] and [`sig_func_parts`] look
/// through the `forall` binder from there.
fn constrained_decl_sig(decl: &Decl) -> Option<&crate::ast::TypeExpr> {
    fn constrained_node(te: &crate::ast::TypeExpr) -> Option<&crate::ast::TypeExpr> {
        match te {
            te @ crate::ast::TypeExpr::TConstrained(..) => Some(te),
            crate::ast::TypeExpr::TForall(_, inner) => constrained_node(inner),
            _ => None,
        }
    }
    decl.sig().and_then(constrained_node)
}

/// The `(class, type variable)` constraints of a signature, looking through a
/// `forall` wrapper. Empty for an unconstrained signature.
pub(crate) fn sig_constraints(sig: &crate::ast::TypeExpr) -> &[(String, String)] {
    match sig {
        crate::ast::TypeExpr::TConstrained(cs, _) => cs,
        crate::ast::TypeExpr::TForall(_, inner) => sig_constraints(inner),
        _ => &[],
    }
}

/// Turn a signature's `(class, type-variable NAME)` context into a scheme's
/// `(class, type-variable ID)` constraints.
///
/// `vars` is the name→type map the signature conversion ([`decl_sig_tys`])
/// produced for the scheme's value type, so a variable the type mentions keeps
/// the SAME id in the constraint — that is what lets a later dictionary
/// argument be paired with the parameter it witnesses. A recorded constraint's
/// variable therefore ALWAYS occurs in the scheme type.
///
/// Two contexts are not recorded:
///
/// - a context over a DECLARED type (`Ix Int => …`), which is already
///   discharged by that instance;
/// - a context variable the substitution already pinned to a concrete type,
///   which needs no dictionary parameter.
fn scheme_constraints(
    ctx: &mut Ctx,
    sig: &crate::ast::TypeExpr,
    vars: &HashMap<String, ValueTy>,
) -> Vec<(String, TypeVarId)> {
    let env = &ctx.env;
    let mut out: Vec<(String, TypeVarId)> = Vec::new();
    for (class, var) in sig_constraints(sig) {
        if is_declared_type_name(&env, var) {
            continue;
        }
        // A context variable the signature's arguments and result never
        // mention (`C i => Double`) has no type variable IN the scheme to pair
        // with, so there is nothing a dictionary parameter could witness. Such
        // a signature is AMBIGUOUS, which Haskell 2010 rejects outright; rill
        // has no ambiguity check today (an open defect tracked separately, and
        // one this change does not introduce — such a signature compiles at the
        // branch's base commit), so the constraint is dropped here rather than
        // paired with an invented id that no call site could ever solve.
        let Some(t) = vars.get(var) else {
            continue;
        };
        let id = match ctx.subst.resolve_value(t) {
            ValueTy::Var(v) | ValueTy::TyConVar(v) => v,
            // Solved to a concrete type: no dictionary parameter needed.
            _ => continue,
        };
        out.push((class.clone(), id));
    }
    out
}

/// The class constraints an UNSIGNED definition's body DEMANDED, recovered from
/// the residuals that mention a variable of its own scheme.
///
/// A signature states the context (`f :: Fractional a => …`), and
/// [`scheme_constraints`] reads it from there. With no signature there is
/// nothing to read, so the body's demands are the context — and dropping them
/// was the defect this records: `f x = x * 2.0` inferred `Fractional a => a ->
/// a`, but its scheme carried NO constraints, so applying it at `Int` never
/// discharged `Fractional Int` and rill answered `2.0` where GHC 9.10.3 reports
/// `No instance for 'Fractional Int'`.
///
/// The pairing rule is the signature path's, for the same reason: a residual
/// whose variable is invisible in the scheme (an ambiguous `C b => Double`) has
/// no dictionary parameter to witness it, so it is not a constraint of the
/// scheme.
fn inferred_scheme_constraints(ctx: &Ctx, declared: &[TypeVarId]) -> Vec<(String, TypeVarId)> {
    let mut out: Vec<(String, TypeVarId)> = Vec::new();
    for r in &ctx.residual {
        let ValueTy::Var(id) = ctx.subst.resolve_value(&ValueTy::Var(r.var)) else {
            continue;
        };
        if !declared.contains(&id) {
            continue;
        }
        if out.iter().any(|(c, v)| c == &r.class && *v == id) {
            continue;
        }
        out.push((r.class.clone(), id));
    }
    out
}

/// The function-shaped body of a signature: `forall` binders and a class
/// context wrappers are transparent, so `C v => a -> b` and `forall v. a -> b`
/// both answer their `(argument types, result type)`. A signature that is not a
/// function type (a nullary definition) has no arguments and is its own result.
///
/// A synonym at the signature root that expands to a `forall` is NOT stripped
/// here (the function has no environment); the scheme converters expand such a
/// root before splitting it with [`signature_root_after_alias`].
pub(crate) fn sig_func_parts(
    sig: &crate::ast::TypeExpr,
) -> (&[crate::ast::TypeExpr], &crate::ast::TypeExpr) {
    match sig {
        crate::ast::TypeExpr::TForall(_, inner) | crate::ast::TypeExpr::TConstrained(_, inner) => {
            sig_func_parts(inner)
        }
        crate::ast::TypeExpr::TFunc(args, ret) => (args, ret),
        other => (&[], other),
    }
}

/// Expand a synonym at the root of a signature (in `from`'s scope) so its
/// outer `forall`/context prefix is visible to [`sig_func_parts`] and the
/// scheme builders. Returns the original expression when it is not a synonym
/// that expands to a `forall`.
pub(crate) fn signature_root_expanded(
    env: &TypeEnv,
    from: ModuleId,
    sig: &crate::ast::TypeExpr,
) -> crate::ast::TypeExpr {
    if let crate::ast::TypeExpr::TName(n) = sig {
        if let Some(expanded) = env.alias_expands_to_forall(n, from) {
            return expanded;
        }
    }
    sig.clone()
}

/// A definition signature converted to value types: the parameter types, the
/// result type, and the name→variable map the call site fills while solving the
/// signature's type variables.
type DefSigTys = (Vec<ValueTy>, ValueTy, HashMap<String, ValueTy>);

/// Convert a definition signature (`mk :: Ix i => Tuple2 i i -> Double -> Double`)
/// into its parameter and RESULT value types. Every signature type variable —
/// the class variables of the context included — becomes a fresh unification
/// variable shared by name, so a call site solves them by unifying its
/// arguments (`Tuple2 Var(i) Var(i)` vs `Tuple2 Int Int` → `i := Int`).
///
/// Returns the variable map too: it is where the constraint discharge reads the
/// solved class variable (`i → Int`).
fn decl_sig_tys(ctx: &mut Ctx, sig: &crate::ast::TypeExpr) -> Result<DefSigTys, CompileError> {
    let module = ctx.module;
    let env = &ctx.env;
    decl_sig_tys_conv(env, module, sig, || ValueTy::Var(ctx.bump()))
}

/// [`decl_sig_tys`] without a `Ctx`: `fresh` supplies fresh variables.
fn decl_sig_tys_conv(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    sig: &crate::ast::TypeExpr,
    mut fresh: impl FnMut() -> ValueTy,
) -> Result<DefSigTys, CompileError> {
    // A root synonym that expands to a forall becomes the signature's outer
    // quantifier, exactly as the spelled-out `forall` would.
    let expanded = signature_root_expanded(env, from, sig);
    let (arg_tes, ret_te) = sig_func_parts(&expanded);
    for part in arg_tes.iter().chain(std::iter::once(ret_te)) {
        env.check_type_kind(part, Span::new(0, 0))?;
    }
    let mut vars: HashMap<String, ValueTy> = HashMap::new();
    // No class variable is special here: a context's class variables are
    // ordinary type variables until a call site solves them, so the empty
    // class-var name never matches a signature name.
    let subst = ClassVarSubst::Ctor(String::new(), Vec::new());
    let params: Vec<ValueTy> = arg_tes
        .iter()
        .map(|a| conv(env, from, "", &subst, &mut vars, &mut fresh, a))
        .collect();
    let ret = conv(env, from, "", &subst, &mut vars, &mut fresh, ret_te);
    Ok((params, ret, vars))
}

/// Whether `name` is a DECLARED type rather than a signature type variable
/// (`Double`, `Tuple2`, a user `data` type).
///
/// A thin alias for [`TypeEnv::is_type_name`] — the registry is the ONE
/// predicate, so this cannot drift from the resolver
/// ([`TypeEnv::vty_of_name`]) again.
pub(crate) fn is_declared_type_name(env: &TypeEnv, name: &str) -> bool {
    env.is_type_name(name)
}

/// Discharge a constrained definition's class context against the types a call
/// site solved.
///
/// A class variable that is still UNRESOLVED defers: the call may sit inside
/// another constrained body whose own call site eventually pins it. A concrete
/// type with no registered instance is a COMPILE ERROR — there is no runtime
/// dictionary to fall back to, so the error must not be postponed.
pub(crate) fn discharge_def_constraints(
    env: &TypeEnv,
    from: ModuleId,
    decl_name: &str,
    sig: &crate::ast::TypeExpr,
    bindings: &HashMap<String, ValueTy>,
    span: Span,
) -> Result<(), CompileError> {
    for (class, var) in sig_constraints(sig) {
        let Some(bound) = bindings.get(var) else {
            continue;
        };
        // Not concrete at this call site: defer to the enclosing context.
        if matches!(
            bound,
            ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
        ) {
            continue;
        }
        // An arity-0 class (`Ix i`) keys its instances by the FULL applied type
        // (`Tuple2 Int Int`); a constructor class (`Monad m`) by the constructor
        // name (`Maybe`). Mirrors `method_dispatch_key`.
        let arity = env.class_of(class, from).map(|c| c.arity).unwrap_or(0);
        let key = if arity == 0 {
            crate::types::ty::value_type_key(env, bound)
        } else {
            env.type_name_of_vty(bound)
        };
        let Some(key) = key else {
            continue;
        };
        // A `C a` constraint is satisfiable by an instance of `C` OR of a
        // SUBCLASS of `C`: System FC's subclass dictionary CONTAINS the
        // superclass one, so `Ord a` supplies an `Eq a` constraint and
        // `Integral a` supplies `Real`/`Enum`/`Ord`/`Num`. The direction is the
        // whole judgement, and getting it backwards was a bug: asking for the
        // constraint class's SUPERclasses instead let `instance Num Double`
        // answer `Integral Double` (every class entails `Num`... except that
        // `Num` entails nothing, so `Num`'s own instance answered `Integral`'s
        // demand) — which is why `g :: Double -> Double -> Double;
        // g x y = gcd x y` compiled where GHC reports `No instance for
        // Integral Double`. Candidate suppliers are therefore the classes that
        // ENTAIL `class`, i.e. `class` itself and its subclasses.
        let suppliers: Vec<String> = env
            .class_entries_from(from)
            .into_iter()
            .map(|(c, _)| c)
            .filter(|c| env.entails(c, class.as_str(), from))
            .collect();
        let suppliers: Vec<&str> = suppliers.iter().map(String::as_str).collect();
        // An instance is registered under ONE of two spellings, and both are
        // legitimate: a POLYMORPHIC head (`instance Num (Ratio a)`) registers
        // under the bare constructor (`Ratio`, covering every field type), while
        // a CONCRETE head (`instance Eq (Ratio Integer)`) registers under the
        // full application (`Ratio Integer`, covering only that instantiation).
        // Asking for only the first is what made `g :: Num a => a` at
        // `Ratio Integer` answer "no instance of Num": the `Num` instance IS the
        // polymorphic one, so its key is the head. Both spellings are therefore
        // tried, and a match on either is a match.
        let head_key = env.type_name_of_vty(bound);
        let registered = suppliers.iter().any(|c| {
            env.instance_of(c, key.as_str(), from).is_some()
                || head_key
                    .as_deref()
                    .is_some_and(|h| env.instance_of(c, h, from).is_some())
        });
        if !registered {
            return Err(CompileError::Type {
                msg: format!(
                    "no instance of `{class}` for type `{key}` (constraint of `{decl_name}`)"
                ),
                span,
            });
        }
    }
    Ok(())
}

/// How many type VARIABLES a value type still contains — the measure
/// [`bind_refining`] uses to decide which of two bindings says more.
fn tyvar_weight(v: &ValueTy) -> usize {
    match v {
        ValueTy::Var(_) | ValueTy::TyConVar(_) => 1,
        ValueTy::TyConApp(_, args) => 1 + args.iter().map(tyvar_weight).sum::<usize>(),
        ValueTy::Con(_, _, args) => args.iter().map(tyvar_weight).sum(),
        ValueTy::Thunk(a, r) => tyvar_weight(a) + tyvar_weight(r),
        ValueTy::Dict(_) => 1,
        _ => 0,
    }
}

/// How much STRUCTURE a value type carries — the tie-break [`bind_refining`]
/// uses when two candidates contain the same number of type variables.
///
/// The variable count alone cannot separate a bare constructor head from a
/// fully applied one: `Tuple2` and `Tuple2 Integer Integer` both contain ZERO
/// variables, so `bind_refining` treated them as equally informative and kept
/// whichever arrived first. Measured on `ixmap`'s `(i -> j)` / `Array j e`: the
/// lambda's result was the partial head `Tuple2` and the `Array` position named
/// `Tuple2 Integer Integer`; the head won, `j := Tuple2`, and the index of the
/// inner accessor became the ELEMENT type — `Ix Double` — which has no instance.
///
/// A type that applies its constructor to arguments says strictly more than the
/// bare head, so this counts the nodes a type builds.
fn ty_structure_weight(v: &ValueTy) -> usize {
    match v {
        ValueTy::Var(_) | ValueTy::TyConVar(_) => 1,
        ValueTy::TyConApp(_, args) => 1 + args.iter().map(ty_structure_weight).sum::<usize>(),
        ValueTy::Con(_, _, args) => 1 + args.iter().map(ty_structure_weight).sum::<usize>(),
        ValueTy::Thunk(a, r) => 1 + ty_structure_weight(a) + ty_structure_weight(r),
        ValueTy::Dict(_) => 1,
        _ => 1,
    }
}

/// Record `pat := actual`, preferring the MORE INFORMATIVE of two answers.
///
/// A signature variable can be reached through several parameters whose
/// positions are not equally informative (`ixmap`'s lambda result is a bare
/// `Var`, its `Array` index is concrete). Taking whichever came first made the
/// inferred answer depend on parameter ORDER; choosing the more informative one
/// makes it order-independent, which is the property the language has.
///
/// "More informative" is decided in two steps, and the second is not optional:
///
/// 1. FEWER type variables wins (`Var` vs `Tuple2 Integer Integer`);
/// 2. on a tie, MORE STRUCTURE wins — a bare constructor head (`Tuple2`) and its
///    full application (`Tuple2 Integer Integer`) contain the same zero
///    variables, but only the second says what the components are. Comparing
///    the variable count alone kept the head and turned `ixmap`'s index into
///    the ELEMENT type (`Ix Double`, which has no instance). See
///    [`ty_structure_weight`].
///
/// Two candidates of equal weight and equal structure are left alone: inference
/// already rejected an inconsistent call, and guessing between them here would
/// be worse than keeping the first.
fn bind_refining(pat: &str, actual: &ValueTy, out: &mut HashMap<String, ValueTy>) {
    let more_informative = match out.get(pat) {
        Some(prev) => {
            let (new_vars, prev_vars) = (tyvar_weight(actual), tyvar_weight(prev));
            // FEWER variables wins; on a tie, MORE structure wins. The two
            // directions are opposite, which is why this is not one tuple
            // comparison: `(vars, structure) <` would prefer the BARE head on a
            // tie, and that is exactly the defect being fixed here.
            new_vars < prev_vars
                || (new_vars == prev_vars
                    && ty_structure_weight(actual) > ty_structure_weight(prev))
        }
        None => true,
    };
    if more_informative {
        out.insert(pat.to_string(), actual.clone());
    }
}

/// Bind the type variables of a signature pattern (`Tuple2 i i`) to the concrete
/// call-site types they stand for (`Tuple2 Int Int` → `i := Int`).
///
/// Lowering has no unification substitution, so this structural match is how it
/// recovers a constrained definition's class variable from the already-lowered
/// argument types.
///
/// A variable may be reached by SEVERAL parameters, and the positions are not
/// equally informative. Measured on `ixmap`'s `(i → j)` / `Array j e`:
///
/// ```text
/// arg 0  `Tuple2 i i`   → Tuple2 (Tuple2 Integer Integer) (Tuple2 Integer Integer)   i ✅
/// arg 1  `i -> j`       → Thunk(…, Tuple2 Var(294) Var(288))                          j = Var ❌
/// arg 2  `Array j e`    → Array (Tuple2 Integer Integer) Double                       j ✅ but ignored
/// ```
///
/// The lambda's RESULT is a bare `Var` (its body was not yet typed), while the
/// `Array` position carries the real index type. First-binding-wins left `j` a
/// variable, and the `Var` then became `Double` through the old fallback —
/// so the ANSWER depended on the order the parameters were visited in, which is
/// not a property of the program.
///
/// This therefore REFINES: a binding already made is replaced when the new
/// actual type is strictly more concrete. Two equally concrete but different
/// types are left alone (inference already rejected an inconsistent call, and
/// guessing between them here would be worse than keeping the first).
pub(crate) fn bind_sig_type_vars(
    env: &TypeEnv,
    pat: &crate::ast::TypeExpr,
    actual: &ValueTy,
    out: &mut HashMap<String, ValueTy>,
) {
    match pat {
        crate::ast::TypeExpr::TName(n) => {
            if !is_declared_type_name(env, n) {
                bind_refining(n, actual, out);
            }
        }
        crate::ast::TypeExpr::TApp(head, args) => {
            let actual_args: &[ValueTy] = match actual {
                ValueTy::Con(_, _, a) => a,
                _ => &[],
            };
            if !is_declared_type_name(env, head) {
                // A type-constructor variable used as a head (`m a`): bind it
                // to the bare constructor (`m := Maybe`), the value-type form
                // the instance registry is keyed by.
                if let Some(c) = env.type_name_of_vty(actual) {
                    bind_refining(
                        &head.clone(),
                        &ValueTy::Con(env.intern(&c), env.builtin_owner(&c), vec![]),
                        out,
                    );
                }
            }
            // A synonym HEAD expands first, so the pattern's arguments line up
            // with the actual type's spine: with `type F = Tuple2 Int`, the
            // pattern `F a` is `Tuple2 Int a` and binds `a` to the SECOND
            // argument, not the first.
            let (_, args) = env.expand_alias_head(head, args.clone());
            for (a, av) in args.iter().zip(actual_args.iter()) {
                bind_sig_type_vars(env, a, av, out);
            }
        }
        crate::ast::TypeExpr::TFunc(args, ret) => {
            // A signature's parameters match the NEST one level at a time:
            // bind the first parameter against the arrow's argument and recurse
            // for the rest against its result.
            if let ValueTy::Thunk(arg, r) = actual {
                if let Some(first) = args.first() {
                    bind_sig_type_vars(env, first, arg, out);
                }
                if args.len() > 1 {
                    let rest = crate::ast::TypeExpr::TFunc(args[1..].to_vec(), ret.clone());
                    bind_sig_type_vars(env, &rest, r, out);
                } else {
                    bind_sig_type_vars(env, ret, r, out);
                }
            }
        }
        crate::ast::TypeExpr::TForall(_, inner) | crate::ast::TypeExpr::TConstrained(_, inner) => {
            bind_sig_type_vars(env, inner, actual, out);
        }
        crate::ast::TypeExpr::TUnboxedTuple1(a) => {
            if let ValueTy::UnboxedTuple1(x) = actual {
                bind_sig_type_vars(env, a, x, out);
            }
        }
        crate::ast::TypeExpr::TUnboxedTuple2(a, b) => {
            if let ValueTy::UnboxedTuple2(x, y) = actual {
                bind_sig_type_vars(env, a, x, out);
                bind_sig_type_vars(env, b, y, out);
            }
        }
        crate::ast::TypeExpr::TUnboxedTuple3(a, b, c) => {
            if let ValueTy::UnboxedTuple3(x, y, z) = actual {
                bind_sig_type_vars(env, a, x, out);
                bind_sig_type_vars(env, b, y, out);
                bind_sig_type_vars(env, c, z, out);
            }
        }
    }
}

/// Convert a signature type expression into a value type with the call-site
/// class-variable bindings substituted (`Tuple2 i i` + `i := Int` → `App("Tuple2",
/// [Int, Int])`). Variables the call site did not solve become fresh
/// unification variables, shared by name through `vars`.
pub(crate) fn sig_ty_to_vty(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    te: &crate::ast::TypeExpr,
    bindings: &HashMap<String, ValueTy>,
    vars: &mut HashMap<String, ValueTy>,
    fresh: &mut dyn FnMut() -> ValueTy,
) -> Result<ValueTy, CompileError> {
    env.check_type_kind(te, Span::new(0, 0))?;
    Ok(sig_ty_to_vty_inner(env, from, te, bindings, vars, fresh))
}

fn sig_ty_to_vty_inner(
    env: &TypeEnv,
    from: crate::types::ty::ModuleId,
    te: &crate::ast::TypeExpr,
    bindings: &HashMap<String, ValueTy>,
    vars: &mut HashMap<String, ValueTy>,
    fresh: &mut dyn FnMut() -> ValueTy,
) -> ValueTy {
    // ONE CONVERSION RULE.
    //
    // There used to be four implementations of `TypeExpr -> ValueTy`
    // (`conv`, this one, `type_expr_to_vty`, and `class_var_pattern`), each
    // carrying a different subset of the invariants — and the subsets differed
    // in ways that produced real defects: `type_expr_to_vty` had no `vars` map,
    // so `b` and `c` in `arr :: (b -> c) -> a b c` collapsed to one variable
    // (measured: `a b b`), and `class_var_pattern` spelled the class variable as
    // the CONSTRUCTOR `Con("a", …)`, which nothing concrete could unify with.
    //
    // `conv` is the ONE rule: the class variable goes through `subst`, every
    // other type variable gets ONE fresh variable per NAME, and a
    // higher-kinded variable in head position becomes `TyConApp` rather than a
    // nominal constructor. This function is now the `conv` call with no class
    // variable to substitute — `bindings` is `conv`'s `class_var_subst`, which
    // is exactly the "this name is already decided" role it plays there.
    let subst = match bindings {
        b if b.is_empty() => ClassVarSubst::Ctor(String::new(), Vec::new()),
        _ => ClassVarSubst::Ty(ValueTy::Var(u32::MAX)),
    };
    // A `bindings` entry is per-NAME, which `conv` expresses through `vars`: seed
    // it so an already-decided name keeps its type.
    for (k, v) in bindings {
        vars.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let subst = if bindings.is_empty() {
        subst
    } else {
        ClassVarSubst::Ctor(String::new(), Vec::new())
    };
    conv(env, from, "", &subst, vars, fresh, te)
}

/// Validate every instance's method bodies at compile time, even when the
/// instance is never called. Each body must infer to a single value channel
/// (or a bare literal) with its parameters bound to values of the class
/// signature's types (the class var substituted by the concrete constructor).
///
/// Every instance HEAD is KIND-checked here, prelude instances included
/// ([`TypeEnv::check_instance_head`]): the class variable's kind comes from the
/// class's arity, so `instance Functor Tuple2` (`* -> * -> *` bound to a `* -> *`
/// variable) and `instance Functor Int` (a type, not a constructor) are kind
/// errors. The recursion guard applies here too, so self-inlining bodies are
/// rejected even when the instance is dead code.
fn validate_instances(ctx: &mut Ctx) -> Result<(), CompileError> {
    // Clone the (class, type) keys so inference (which mutates ctx) does not
    // invalidate the iteration borrow.
    // SORTED. The keys come from a `HashMap`, so their iteration order changes
    // between runs (measured: 9 distinct orders in 12 passes). Validation
    // returns on the FIRST error, so an unsorted walk made the reported
    // diagnostic depend on the hash seed: one instance with two real defects
    // (`bind` unknown AND `return` recursive) reported either, at random.
    // A compiler must report the same thing twice for the same input.
    // THE CONTEXT'S OWN MODULE, and nothing else. A `Ctx` types exactly one
    // module (`Self::module`), so a body it types must be one that module
    // DECLARED. Walking `ctx.env.symbols.values()` here read every module's
    // instances through this one context: a prelude instance body was typed with
    // the USER's module as its scope, so `data Maybe = Maybe { v: Double }` in a
    // user module turned the prelude's `instance Functor Maybe` body
    // (`case m of { Nothing -> … }`) into `unknown constructor 'Nothing' for
    // 'Maybe'` — merely DECLARING a colliding type failed the compile, which
    // GHC 9.10.3 accepts (a local declaration shadows the import).
    //
    // Each module validates its own instances in its own phase instead: the
    // prelude in the prelude's context, `Main` in `Main`'s. No cross-module walk,
    // and no ambient "current module" that has to be switched and restored —
    // that switching IS the shared mutable state this whole change removes.
    let mut keys: Vec<(String, String)> = ctx
        .env
        .symbols
        .get(&ctx.module)
        .into_iter()
        .flat_map(|syms| syms.instances.iter())
        .flat_map(|(class, by_ty)| by_ty.keys().map(|ty_name| (class.clone(), ty_name.clone())))
        .collect();
    keys.sort();
    // EVERY defect is checked, not just the first. Stopping at the first error
    // hid real ones: an instance whose body named an unknown identifier AND
    // recursed reported only whichever the walk reached first, so the unknown
    // name was never seen in 7 of 10 runs. A unit with two defects has two
    // defects; the first (in sorted order) is reported, and the rest are
    // reported by the NEXT compile — a normal, deterministic repair loop.
    let mut first_error: Option<CompileError> = None;
    for (class, ty_name) in keys {
        let info = ctx
            .env
            .instances_of(class.as_str(), ctx.module)
            .into_iter()
            .find(|(k, _)| k == ty_name.as_str())
            .map(|(_, i)| i)
            .unwrap();
        // Kind check the HEAD — for EVERY instance, prelude ones included. The
        // trust flag below is about BODIES (a prelude body's field names can be
        // shadowed by a user `data` declaration), which does not apply to a
        // head: a head the compiler itself declares must be well kinded, and a
        // failure here is a real prelude defect, not a reason to skip.
        if let Err(e) = ctx
            .env
            .check_instance_head(&class, &info.head, ctx.module, Span::new(0, 0))
        {
            // A bad HEAD still means this instance has no usable body layout,
            // so skip it — but keep checking the others.
            first_error.get_or_insert(e);
            continue;
        }
        // EVERY instance body is typed here, the prelude's included. There is
        // no trust flag: the prelude is ONE MODULE among the imported ones
        // (Haskell 2010 §5.1 — `Main` is a module, `Prelude` is a module, and
        // GHC 9.10.3 measures their declarations as EQUALS: a user `map` is
        // `Ambiguous occurrence 'map'`, listing `Prelude.map` and `Use5.map`).
        //
        // A `from_prelude` exemption used to skip these bodies. That made the
        // SAME source type-check as a user instance and not as a prelude one —
        // measured: `instance Monad W` written by hand compiled, while the
        // identical prelude body surfaced as a lowering-stage error with a
        // worse message. Omitted bodies are exactly where a defect hides.
        //
        // A prelude body that does not type is a REAL defect: fix the body, do
        // not restore the exemption.
        // A constraint / partial-head instance (`instance (Monad m) => Arrow
        // (Kleisli m)`) cannot have its bodies inferred in isolation: the head
        // args are abstract until a call site binds them to concrete types
        // (`Kleisli Maybe Double Double` → `m := Maybe`), and a result-directed
        // method inside (`return (f x)`) needs that concrete type to resolve.
        // Bodies of such instances are inferred (and errors reported) at every
        // CALL SITE instead — the constraint discharge there is the real check.
        if !info.head_args.is_empty() || !info.constraints.is_empty() {
            continue;
        }
        // How the class variable is spelled in the signature conversion: an
        // arity-0 class binds it to the WHOLE instance type (`C (Tuple2 Int Int)`
        // → `Tuple2 Int Int`, an application), a constructor class to the head
        // constructor name (`Functor Maybe` → `Maybe`, so that `f a` becomes
        // `App("Maybe", [a])` rather than the environment's placeholder shape).
        let class_arity = ctx.class_of(&class).map(|c| c.arity).unwrap_or(0);
        let cv_subst = if class_arity == 0 {
            // The class variable is the instance TYPE, and a declared shape
            // carries PLACEHOLDERS (`instance Monoid List` → `Con(crate::types::ty::LIST_TY,
            // [Var(1)])`). Those ids live in the same numeric space as live
            // inference variables, so using the shape verbatim handed the
            // method's own `a` the id 1 that `List`'s shape already occupies —
            // and `a ~ List a` is an infinite type. Measured: `mappend` in
            // `instance Monoid List` failed the occurs-check intermittently
            // (`type variable 1 cannot unify with … Con(#0, [Var(1)])`), because
            // whether `a` landed on id 1 depended on how many variables earlier
            // bodies had burned.
            let shape = info.class_var_ty(&ctx.env, ctx.module);
            let mut bindings: HashMap<u32, ValueTy> = HashMap::new();
            ClassVarSubst::Ty(freshen_placeholders(&shape, &mut bindings, &mut || {
                ValueTy::Var(ctx.bump())
            }))
        } else {
            // ONLY the arguments a PARTIAL head binds travel as leading args.
            // `instance Functor W` binds nothing, so `f a` must build `W a` —
            // one argument. Passing the head's own placeholder args here put
            // TWO on `f a` (`Con("W", [Var(1), Var(12)])`), and the instance
            // body's `m` then could not unify with the real `W a`.
            let all_args: Vec<ValueTy> = match info.class_var_ty(&ctx.env, ctx.module) {
                ValueTy::Con(_, _, a) => a,
                _ => Vec::new(),
            };
            let bound = info.head_args.len().min(all_args.len());
            ClassVarSubst::Ctor(ty_name.clone(), all_args[..bound].to_vec())
        };
        // SORTED for the same reason the instance keys are: `methods` is a
        // `HashMap`, so an instance with two defective methods reported a
        // different one per run. Sorted, the FIRST method is the same every
        // time.
        let mut method_names: Vec<&String> = info.methods.keys().collect();
        method_names.sort();
        // The INSTANCE's identity, not its head name, is what distinguishes two
        // inlinings of one instance. `Ix (Tuple2 a b)` at `Tuple2 Int Int` and at
        // `Tuple2 (Tuple2 Int Int) (Tuple2 Int Int)` are different inlinings;
        // keyed by the head alone the second was refused as "recursive" —
        // measured: the polymorphic pair instance reported
        // ``recursive typeclass method `inRange` for type `Tuple2` ``.
        let instance_id = match &cv_subst {
            ClassVarSubst::Ty(t) => format!("{ty_name} {}", type_key_spelling(&ctx.env, t)),
            ClassVarSubst::Ctor(head, args) => format!("{head} {args:?}"),
            _ => ty_name.clone(),
        };
        for mname in method_names {
            let (params, body) = &info.methods[mname];
            let key = (class.clone(), instance_id.clone(), mname.clone());
            if ctx.method_lifting.contains(&key) {
                // ALREADY BEING CHECKED HIGHER UP THE STACK: legal recursion, not
                // a cycle.
                //
                // `instance Eq a => Eq [a]` (§6.1.3) ends its body in
                // `b == qb` with `b, qb :: [a]` — the SAME instance one level
                // down. This walk is a CHECK (it types every instance body of
                // the module), so re-entering it is exactly the recursive call
                // it is supposed to accept. GHC accepts it: measured,
                // `[1] == [1]` is `True`.
                //
                // Erroring here refused every recursive instance — `Eq [a]`,
                // `Ord [a]`, `Show [a]` — so `[1.0] == [1.0]` and
                // `"ab" == "ac"` did not type at all.
                //
                // A body that really loops without consuming anything never
                // reaches a concrete type, so the residual it leaves is never
                // discharged and stage 3 reports THAT. Measured on GHC:
                // `instance S Double where s x = s x` is `Ambiguous type
                // variable`, not a hang.
                continue;
            }
            ctx.method_lifting.insert(key.clone());
            let saved = ctx.locals.clone();
            // Bind each parameter to the signature-derived type (class var →
            // concrete constructor). Falls back to the instance's bound type for
            // a param count that does not match the signature.
            let (class_var, method_sig) = {
                let class_info = ctx.class_of(&class);
                match class_info.and_then(|c| c.methods.iter().find(|(m, _)| m == mname)) {
                    Some((_, sig)) => (class_info.map(|c| c.var.clone()), Some(sig.clone())),
                    None => (class_info.map(|c| c.var.clone()), None),
                }
            };
            let param_tys = match (class_var.clone(), method_sig.clone()) {
                (Some(cv), Some(sig)) => signature_param_tys(ctx, &cv, &cv_subst, &sig),
                _ => params
                    .iter()
                    .map(|_| resolve_type_name(&ctx.env, ctx.module, &ty_name))
                    .collect(),
            };
            // The method body's EXPECTED result type (from the signature's
            // return, class var → concrete constructor): result-directed method
            // calls inside (`pure x = return x`) resolve by it.
            let body_expected = match (class_var, method_sig) {
                (Some(cv), Some(crate::ast::TypeExpr::TFunc(_, ret))) => Some(
                    signature_param_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &cv,
                        &cv_subst,
                        ret.as_ref(),
                        || ValueTy::Var(ctx.bump()),
                    )
                    .first()
                    .cloned()
                    .unwrap_or(ValueTy::double_ty(&ctx.env)),
                ),
                _ => None,
            };
            for (p, pt) in params.iter().zip(param_tys.iter()) {
                ctx.locals
                    .insert(p.clone(), ArrowTy::value_channel(pt.clone()));
            }
            // An INSTANCE body: its context comes from the instance head, not
            // from a definition signature, so the §4.1.3 check is not this
            // walk's to make.
            let saved_in_instance = ctx.in_instance_body;
            ctx.in_instance_body = true;
            // The body's DICTIONARY SELECTIONS are NOT the module's. This walk
            // types the Prelude's instance bodies too (every instance body is
            // checked, as GHC checks it), and without this save/restore their
            // selections leaked into `TypedModule::dict_selections` — measured:
            // `main = 1.0` ended with 39 selections, every span inside the
            // PRELUDE, and lowering built 7 dictionaries (`Num`/`Eq`/`Ord` over
            // `Integer`/`Double`/`Int`) for a program GHC compiles to nothing but
            // `D# 1.0##` and which mentions no class at all.
            //
            // Selections belong to code that will be LOWERED, and an instance
            // body reached only through this check is not: a method's dictionary
            // needs are re-derived at its real call sites (which is also why
            // `head_args`/`constraints` instances skip this walk entirely). So
            // the walk is a CHECK, and a check must not edit the program.
            let saved_selections = std::mem::take(&mut ctx.dict_selections);
            // The parameters above were bound as LOCALS from the equation's
            // leading λ-nest, and the body still carries that nest — so it is
            // peeled before typing. Typing the nest would bind each parameter a
            // second time inside the λ, and the two bindings disagree about the
            // type (measured: `cannot resolve method `*>` of `Applicative`: the
            // argument type does not apply `f``).
            let (_, checked_body) = crate::types::ty::peel_lambda_nest(params.len(), body);
            let res =
                infer_method_value_vty_expected(ctx, checked_body, "body", body_expected.clone());
            ctx.dict_selections = saved_selections;
            ctx.in_instance_body = saved_in_instance;
            ctx.locals = saved;
            ctx.method_lifting.remove(&key);
            if let Err(e) = res {
                // Keep checking: a later instance may hold an INDEPENDENT
                // defect, and which one is reported must not depend on
                // anything but the sorted key order.
                first_error.get_or_insert(e);
            }
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Type a MODULE: a set of declarations, with no program entry.
///
/// `main` is NOT special here, and that is a fact about Haskell 2010, not a
/// shortcut. §5.1 makes `main` the entry of `module Main`; in any other module
/// it is an ordinary binding. GHC 9.10.3 measures both halves:
///
///   module Main where main = 1.0  →  No instance for 'Fractional (IO t0)'
///   module Foo  where main = 1.0  →  compiles to a `Double` CAF
///
/// This function types DECLARATIONS — the `module Foo` case — so a `main`
/// binding of a bare value is legal through it. The entry contract belongs to
/// whoever RUNS a program, and lives in [`crate::ProgramRunner`].
///
/// `mode` is the mode to type in, and the FILE decides which one actually
/// applies: a `{-# MODE … #-}` pragma wins over the argument, and the argument
/// fills the gap. Without the fill-in, a caller passing `Complete` got a Strict
/// environment (the AST's default), so `lazy-prelude` was never compiled and
/// every name behind it was unreachable — measured before this was handled
/// here, at the one public entry.
///
/// One name, not three. This used to be a chain — `infer_module` delegating to
/// `infer_program_with` delegating to `infer_program` — where the two outer
/// entries did nothing but clone the AST and default the mode, and all three
/// answered identically on every input (measured, including the `Main`/non-`Main`
/// split that the discriminator actually decides). The bodies are now one
/// function plus the mode resolution, and the internal one is private: the
/// "module" name is what the result IS.
pub fn infer_module(m: &Module, mode: Mode) -> Result<TypedModule, CompileError> {
    let mut m = m.clone();
    if !m.mode_explicit {
        m.mode = mode;
    }
    // DESUGAR IS A STAGE OF INFERENCE, not a duty of every caller.
    //
    // The parser produces SURFACE forms — equation sets, guards, `where`, `do`,
    // operator sections, standalone signatures — and inference is written
    // against the CORE ones (`Expr::Match` is the only branching form). Making
    // that split every caller's responsibility meant every NEW caller had to
    // remember it and three did not: `import_embedded_module` registered the
    // Prelude with no instance bodies at all (measured: `instance Monad (ST s)`
    // arrived with no methods and `>>=` reported "no instance"), the derived
    // instance template registered empty tuple `Show`s, and a test helper
    // calling this function directly lost every method of every instance.
    //
    // Idempotent, so a caller that already desugared (the program pipeline does,
    // before this call) is unaffected: `desugar_decls` returns an `Eval` it was
    // given unchanged, and `curry_expr` has nothing to split in a unary `Apply`.
    //
    // THE MODULE'S ID IS ISSUED BEFORE ANYTHING IS BUILT.
    //
    // Every `Expr::Ref` carries the module whose text wrote it (§5.5.2), and
    // desugaring CREATES references (`do` becomes `>>=`, guards become matches,
    // sections become lambdas). Those nodes need the real id: a placeholder
    // would be indistinguishable from a genuine owner and every consumer would
    // have to remember to overwrite it. A compilation unit is ONE module (§5.1),
    // so its id is issued once, here, before the first node exists.
    let module_name = module_name_of(&m);
    let mut env = TypeEnv::with_builtins_mode(m.mode);
    let main_module = env.begin_named_module(&module_name);
    // THE TEXT IS THIS MODULE'S (§5.1). The desugaring stage creates the same
    // fact again from scratch (`>>=` from a `do`, a match from a guard), so the
    // stamp is applied AFTER it, to the whole tree, once.
    crate::desugar::desugar_program(&mut m, main_module)?;
    m.adopt(main_module);
    infer_module_in(m, main_module, env)
}

/// Build the static call graph over fragment-valued definitions: the names that
/// can own a runtime dispatch chain, and an edge `A → B` for every statically
/// named call from `A`'s body to `B`.
///
/// How a declaration's body relates to its own name — GHC Core's
/// `NonRec`/`Rec` split, as a value a lowering pass can branch on.
///
/// A `NonRec` binding's body does not name the binding itself, so the body can
/// be put IN PLACE of every reference: compile it once, hand the result over,
/// and never look the name up again. A `Rec` binding's body does name it (itself
/// or through a partner), so putting the body in place would expand forever —
/// it must be compiled ONCE into a SHARED cell and every reference, including
/// the one in its own body, reads that cell.
///
/// The distinction is not a performance hint. It decides WHERE a body is
/// compiled:
///
/// * `NonRec` — at the binding, before any reference exists;
/// * `Rec` — in the shared cell, which is created BEFORE the body compiles so
///   the body's self-reference reads it.
///
/// MEASURED, and the reason this exists: lowering had no such answer, so every
/// reference lowered the body again. `Data.Foldable`'s `foldlOverList` — a body
/// that names itself — was compiled 1320 times in one program
/// (`length (arrayElems (array ((0, 999)) [(999, 3.5)]))`) until the compiler
/// aborted with `stack overflow`.
///
/// The split is computed from the CALL GRAPH the type checker already builds
/// ([`decl_call_graph`]) rather than from a name list: "recursive" is a property
/// of the edges, so it cannot drift from the one definition of an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingGroup {
    /// The body never names the binding: it may be compiled (and put) in place.
    NonRec,
    /// The body names the binding, directly or through a partner: one shared
    /// cell, read by every reference.
    Rec,
}

/// Which group each of `decls`' bindings belongs to.
///
/// A name is `Rec` when it lies on a cycle of the call graph — including a
/// one-node cycle (`f x = f x`) — and `NonRec` otherwise. Names that are not
/// call-graph NODES at all (a constant, a data type, an instance) are absent:
/// asking about them is a caller error, and inventing an answer would hide it.
///
/// The traversal is an explicit-stack reachability search, so a deep chain
/// cannot overflow the compiler's own stack — the failure mode this whole
/// facility exists to remove.
pub(crate) fn binding_groups(decls: &[Decl]) -> HashMap<String, BindingGroup> {
    let (nodes, edges) = decl_call_graph(decls);
    let mut out: HashMap<String, BindingGroup> = HashMap::new();
    // Adjacency, built once: a reachability query per node over a flat edge list
    // would be O(n²·e) on a Prelude-sized module.
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (src, dst) in &edges {
        adj.entry(src.as_str()).or_default().push(dst.as_str());
    }
    for start in &nodes {
        // Reaching `start` again from its own body means `start` is on a cycle.
        let mut stack: Vec<&str> = adj.get(start.as_str()).cloned().unwrap_or_default();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut recursive = false;
        while let Some(cur) = stack.pop() {
            if cur == start.as_str() {
                recursive = true;
                break;
            }
            if !seen.insert(cur) {
                continue;
            }
            if let Some(next) = adj.get(cur) {
                stack.extend(next.iter().copied());
            }
        }
        out.insert(
            start.clone(),
            if recursive {
                BindingGroup::Rec
            } else {
                BindingGroup::NonRec
            },
        );
    }
    out
}

/// Only the CONSTRUCTION is shared, by [`check_recursion`] (which diagnoses a
/// cycle as a Strict-mode error) and [`cyclic_decl_names`] (which uses reachability
/// as the Prelude availability test). Cycle DETECTION is duplicated: here
/// [`cyclic_in_call_graph`] (an explicit-stack reachability search feeding a
/// name set) and in [`check_recursion`] (a recursive DFS that reports the first
/// offending edge with its span). The two could in principle disagree about a
/// pathological graph, so a change to the notion of "recursive" must touch both.
pub(crate) fn decl_call_graph(decls: &[Decl]) -> (HashSet<String>, Vec<(String, String)>) {
    let nodes = fragment_valued_names(decls);
    let mut edges: Vec<(String, String)> = Vec::new();
    // Every node contributes its OWN outgoing edges — including a `let`-bound
    // one collected from inside a body. Walking only the top-level `decls` left a
    // local function with no edges at all, so a `let`/`where` self-call could not
    // close a cycle and lowering then inlined the body into itself until the
    // compiler overflowed (the second half of the local-recursion defect).
    let mut all: Vec<&Decl> = Vec::new();
    for d in decls {
        all.push(d);
        for wd in d.where_decls() {
            all.push(wd);
        }
        if !d.is_type_declaration() {
            collect_let_decls(d.body(), &mut all);
        }
    }
    for d in all {
        // A declaration variant (`g :: Num b => Int -> b;` on its own) carries
        // no expression body, so it has no calls and cannot be a node either.
        if d.is_type_declaration() || !nodes.contains(d.name()) {
            continue;
        }
        collect_static_calls(d.body(), d.name(), &HashSet::new(), &nodes, &mut edges);
    }
    // A METHOD body's calls are the same edges (see `fragment_valued_names`):
    // `m` calling `m` is `m → m`, and `m` calling a helper is `m → helper`.
    for d in decls {
        let bodies: Vec<(String, Expr)> = match d {
            Decl::Instance { method_bodies, .. } => method_bodies.clone(),
            Decl::Class { defaults, .. } => defaults.clone(),
            _ => Vec::new(),
        };
        for (m, body) in bodies {
            collect_static_calls(&body, &m, &HashSet::new(), &nodes, &mut edges);
        }
    }
    (nodes, edges)
}

/// Infer a program against `entry`. Built-in signatures come from the FFI
/// catalog in the type environment (`foreign` declarations); no external
/// signature source is needed.
///
/// Top-level declarations are mutually recursive: all names are visible to all
/// bodies. `mode` is carried onto the returned [`TypedModule`]; the
/// strict/complete distinction gates later pipeline stages (reduce, lower).
///
/// The Prelude is ordinary code and is TYPED FIRST, then merged into one
/// declaration list with the user's. Typing it first is an ORDER requirement (a
/// user `data Tuple2` must not shadow the builtin record the Prelude bodies use),
/// not a separate-namespace one.
/// The name a source file's module has, given its header: Haskell 2010 §5.1
/// spells a headerless file as `module Main where`, so `None` IS `Main`.
///
/// It is a free function because two independent questions read it — the
/// `main :: IO t` contract (§5.1) and the surface's §5.2 default — and they must
/// agree on which module they are talking about.
fn module_name_of(m: &Module) -> String {
    m.module.clone().unwrap_or_else(|| "Main".to_string())
}

/// Whether a module NAME is `Main`, which is where §5.1's entry contract lives.
///
/// A qualified header (`module Foo.Main`) is a DIFFERENT module, so the
/// comparison is whole-name, not a suffix test.
fn is_main_module_name(name: &str) -> bool {
    name == "Main"
}

/// Infer one module: the work [`infer_module`] delegates to once the pragma has
/// been weighed against the caller's argument.
///
/// `mode` is the EFFECTIVE mode — the caller has already resolved the pragma
/// against its own argument, so this function and the `program.mode` it also
/// sees agree. The parameter exists because five decisions below (the prelude
/// `Ctx`, the two recursion gates, the main `Ctx`, and the field written onto
/// the result) read a `Mode` and not the AST field; it is the resolved one.
fn infer_module_in(
    mut m: Module,
    main_module: ModuleId,
    env: TypeEnv,
) -> Result<TypedModule, CompileError> {
    // THE CORE AST ARRIVES HERE ALREADY DESUGARED AND ALREADY ADOPTED.
    //
    // [`infer_module`] owns both steps because both are about the compilation
    // unit as a WHOLE: desugaring rewrites the surface forms, and adoption
    // records that the rewritten text is this one module's (§5.1). Splitting
    // them across two functions is what made room for a SECOND `TypeEnv` and a
    // second module id here — the program then existed twice, and its references
    // pointed at the copy nobody had registered.
    let mode = m.mode;
    let mut env = env;
    // Class/instance declarations are registered by `register_decls` (the
    // same path the category prelude uses).
    // The USER's declarations are registered AFTER the Prelude is typed: a user
    // name that collides with a Prelude one makes the name ambiguous for the
    // PROGRAM, but the Prelude's own bodies must type against the Prelude's own
    // declarations, not against a name the user happens to reuse (GHC: a module
    // sees its imports plus itself, never a later module's names).
    //
    // The USER's own definitions, captured BEFORE the Prelude merge below. This
    // is the list Strict mode's recursion check inspects: the Prelude is
    // trusted library code, so a recursive prelude decl such as `from` must not
    // make every Strict-mode program fail.
    let mut user_decls: Vec<crate::ast::Decl> = m.decls.clone();
    // The Prelude's VALUE definitions (`&&`, `||`, `gcd`, `++`, the array
    // accessors, … — 36 in Strict mode, 37 in Complete) are typed HERE, in their
    // own module context. The Prelude is a DECLARED DEPENDENCY of `Main` (see
    // the implicit imports below), so it is compiled and typed before `Main`
    // registers anything: a user `data Tuple2` adds a SECOND entity and can never
    // change what the Prelude's own bodies project.
    //
    // The Prelude is typed as a WHOLE. One of its decls may call another (`from`
    // is recursive, `gcd` calls `mod`), so it is one module and every one of its
    // schemes is exposed; a user declaration of the same name coexists with it
    // and the ambiguity is reported at the use.
    // The Prelude's declarations, EXCEPT a VALUE definition whose name the user
    // also defines. Two things are being kept apart here:
    //
    //  * the BINDINGS (the name table) keep BOTH — that is what makes the name
    //    ambiguous, and GHC reports `Ambiguous occurrence` at the USE;
    //  * the DECLARATION LIST gets ONE body per value name, because lowering
    //    picks a body to run and two bodies for one name is a contradiction it
    //    asserts against. Which body survives is unobservable: no use of an
    //    ambiguous name can reach either.
    let user_value_names: HashSet<&str> = m
        .decls
        .iter()
        .filter(|d| matches!(d, crate::ast::Decl::Eval { .. }))
        .map(|d| d.name())
        .collect();
    // NO `prelude_decls`. It USED to build a flat list — every compiler module's
    // body except a name the program also defines — and MEASURED as dead: the
    // binding is computed and never read (its only appearance was its own
    // definition). The Prelude is a MODULE, and a reader reaches its bodies
    // through `ModuleInfo::bodies` from `prelude`'s own id; a flat copy beside
    // that is the shape this pipeline keeps removing.
    //
    // The program's OVERRIDE rule stays where it belongs — in resolution, where
    // a local declaration shadows an import (§5.5.2) — instead of being applied
    // by dropping names from a list.
    // One module out: the Prelude is exactly a module whose declarations come
    // from the compiler rather than the source file. It gets `Ctx::for_module`
    // like any other, which is what keeps the fresh-vs-accumulated split in ONE
    // place instead of in two struct literals that could drift apart.
    // EVERY COMPILER MODULE IS TYPED IN ITS OWN SCOPE, IMPORTS FIRST.
    //
    // A module is a module (§5.1): `prelude` is one, `Data.Ix` is one, and each
    // is compiled the way a program is — its imports are ready before its own
    // bodies are checked, and every name it uses resolves in ITS scope. The pass
    // used to check every compiler module's bodies in the PRELUDE's scope, which
    // worked only while the Prelude declared everything those bodies named.
    // MEASURED: the moment `Ix` moved to `Data.Ix` (chapter 14's own home for
    // it), `Data.Array`'s `checkedOffset … = if inRange b ix …` reported
    // "unknown identifier `inRange`" — because `Data.Array` imports `Data.Ix`
    // and the PRELUDE does not.
    //
    // `compiler_module_order` walks the declared dependency graph, so a module
    // is always typed after what it imports. `prelude` is not special: it does
    // not import itself, and its own names arrive through its `Ctx`.
    let prelude_module = env
        .modules
        .iter()
        .find(|(_, m)| m.name == "Prelude")
        .map(|(id, _)| *id)
        .expect("the prelude is a compiled module");
    let mut prelude_out: Option<crate::types::tcx::ModuleOut> = None;
    // A DECLARED TYPE'S INSTANCES COME FROM ITS `deriving` CLAUSE (§4.3.3),
    // and that clause is a fact about the DECLARATION — so it is registered
    // before any module's bodies are typed. The order is not observable in the
    // language; typing a body against an instance that exists is.
    env.derive_eq_ord();
    for module_id in env.compiler_module_order() {
        let bodies: Vec<Decl> = env
            .modules
            .get(&module_id)
            .map(|m| {
                m.bodies
                    .iter()
                    .filter(|d| {
                        // AN INSTANCE COMES TOO. Its method bodies are typed
                        // under the CLASS's signatures (§4.3.1), and skipping
                        // it left every body untyped: MEASURED, `length`'s `0`
                        // and `1` stayed `Num a`, defaulted to `Integer`, and
                        // `length` answered `Integer` where §9.1 says `Int`.
                        matches!(
                            d,
                            Decl::Eval { .. }
                                | Decl::TypeAlias { .. }
                                | Decl::Newtype { .. }
                                | Decl::Instance { .. }
                        ) && d.name() != "main"
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        // A MODULE OF CLASSES AND INSTANCES IS STILL A MODULE.
        //
        // `Data.Ix` declares a class and three instances and no ordinary
        // binding, so this list is empty — and the module used to be SKIPPED,
        // which left it with no `value_tys` at all. Its method bodies then had
        // no recorded types, and lowering — which pastes them in without typing
        // them — could not resolve a nested call inside one (`inRange` of
        // `Ix (Tuple2 a b)` reported "the argument type is not concrete").
        //
        // Typing the module means typing ITS instances too, and that is what
        // `validate_instances` does. A module with no bodies must therefore
        // still enter the pass, with an empty group.
        if bodies.is_empty() && env.modules.get(&module_id).is_none() {
            continue;
        }
        // NO SEED. A module's names arrive through its INTERFACE — `env`
        // resolves a reference along the import chain (§5.5.2) — never through
        // a copy pushed into the context. The seed was exactly that copy: it
        // flattened a module's own names and its imports' into one map, so a
        // name resolved by ORDER OF INSERTION instead of by scope, and a module
        // could see something it never imported.
        let mut mc = Ctx::for_module(std::rc::Rc::new(env.clone()), module_id, mode, &[], 0);
        mc.in_instance_body = true;
        // INSTANCES FIRST, THEN THE MODULE'S OWN BODIES.
        //
        // A body is typed against the INSTANCES its methods select, and a
        // module's instances are as much its declarations as its definitions
        // are. Typing the bodies first meant a body could not see an instance
        // written beside it: MEASURED, the Prelude's
        // `take n xs = … n - 1 …` reported "cannot resolve method `-` of
        // `Num`: the argument type is not concrete", because `instance Num Int`
        // lives in the same module and had not been typed yet. The SAME source
        // in a user module compiled, where the Prelude's instances arrived
        // through the import chain.
        //
        // Order inside one module is not observable in Haskell (§4.5: a
        // declaration group's instances are in scope throughout), so this is
        // the shape the language states.
        infer_decl_group(&mut mc, &bodies)?;
        if std::env::var("ZNOVAL").is_err() {
            validate_instances(&mut mc)?;
        }
        let out = mc.into_module_out();
        if let Some(m) = env.modules.get_mut(&module_id) {
            m.value_tys = out.value_tys.clone();
            // THE MODULE'S OWN LITERALS, so a CALLER that inlines this module's
            // text does not restate them (see `literal_ty_at`).
            m.literal_tys.extend(out.literal_tys.clone());
            let out_schemes: Vec<(String, Scheme)> = out
                .schemes
                .iter()
                .map(|(n, s, _)| (n.clone(), s.clone()))
                .collect();
            fill_module_values(m, &out_schemes);
        }
        if module_id == prelude_module {
            prelude_out = Some(out);
        }
    }
    let prelude_out = prelude_out;
    // The user's own declarations join the registry now, AFTER the Prelude was
    // typed. A name the Prelude already declares gains a SECOND binding here,
    // which is exactly the ambiguity the resolver reports at the use.
    //
    // The USER's declarations only — never `program.decls`, which by now has the
    // Prelude's own declarations MERGED IN. Registering that list bound every
    // Prelude `newtype` twice (`IO`/`ST`/`STM` in module 2 and again here),
    // making `IO Double` an `Ambiguous occurrence` for every program. The
    // `data`/`sum` declarations this merge carries never showed the defect
    // because `register_decls` deliberately does not handle them.
    //
    // The program IS `module Main` (Haskell 2010 §5.1) — a module like any
    // other, registered under its own name so a collision with an imported
    // module (the prelude included) reports WHICH two modules collided. It is
    // deliberately given a REAL name: an anonymous id keeps the resolver
    // working but makes every ambiguity diagnostic name a number.
    // THE NAME COMES FROM THE HEADER. A source file IS a module (Haskell 2010
    // §5.1) and its header NAMES it; a headerless file is `Main`. Registering
    // every program as `Main` made `module Test where …` indistinguishable from
    // the real `Main`, so two such modules could not be told apart — and a
    // qualified name is the entity identity.
    let module_name = module_name_of(&m);
    // THE PROGRAM MODULE IMPORTS THE PRELUDE, implicitly — exactly as GHC gives
    // every module `import Prelude` without writing it (Haskell 2010 §5.6.1).
    // `lazy-prelude` under Complete, `prelude` under Strict; either one imports
    // `primitives` and `Compiler`, so the chain supplies the rest.
    //
    // It used to get an EMPTY import list, which was invisible while readers
    // consulted the shared `data_types` table: the table held every module's
    // shapes, so `Main` found `Tuple2` without any route. Reading through
    // OWNERSHIP exposed it — measured: `data_of("Tuple2", main)` was `None` while
    // `data_types` still held `Tuple2`, because `Main` imported nothing.
    // The module was ALREADY REGISTERED under this id by `infer_module`, which
    // had to issue it before desugaring created its first reference. Minting a
    // second one here made the program two modules: the bodies on disk carried
    // id A and `env.add_import`/resolution ran against id B, so `>>=` (a Prelude
    // name, reachable from A) was "unknown in value lowering" from B.
    debug_assert_eq!(env.module_name(main_module), module_name);
    // The program's IMPLICIT imports: the prelude its mode selects (Haskell
    // 2010 §5.6.1) plus the compiler's FFI catalog, which supplies the foreign
    // declarations every module may call (`smooth`, `eq_parametric`, …) and the
    // record types their signatures name.
    //
    // They are imported rather than looked up in a shared table: a program that
    // names `EqConfig` must SEE it, and visibility is what ownership means.
    // THE PRELUDE IS ONE MODULE, and `RLC.lazy` EXTENDS it.
    //
    // §5.6.1 gives a module exactly one implicit import — the Prelude — and that
    // does not change with the evaluation mode: a Complete program still needs
    // `show`, `map`, `Eq`, every name Strict has. What Complete ADDS is the
    // recursive definitions a lazy evaluator can run (`from`), which cannot exist
    // in a Strict program at all.
    //
    // The import used to be a REPLACEMENT (`Complete => "RLC.lazy"`), so a
    // Complete program saw `from` and nothing else of the Prelude.
    // THE §5.6.1 IMPORTS COME FROM THE ONE LIST, not from a copy of it here.
    //
    // `implicit_imports(mode)` states which modules a compilation unit receives
    // without an `import` line: the Prelude its mode selects, plus the FFI
    // catalog. Spelling that list again at this call site is how it drifted —
    // the copy here named `RLC.lazy` for Complete, the function named the
    // Prelude, and nothing forced the two to agree. A module's implicit imports
    // are a property of the MODE, so they are asked of the function that owns
    // that answer.
    for module in env.builtin_modules.clone() {
        if module.implicit_for_units {
            if let Some(id) = env.module_named(module.name) {
                env.add_import(main_module, id);
            }
        }
    }
    // THE MODULE'S OWN IMPORT DECLARATIONS (Haskell 2010 §5.3).
    //
    // Until now `Module::imports` was parsed and never read — measured: the
    // only `ImportDecl` consumers were the parser itself, so `import Nope` on a
    // nonexistent module COMPILED. The graph was stated entirely in Rust
    // (`builtin_dependencies` + the implicit list above), which is why `import`
    // could not be used to reach anything.
    //
    // §5.6.1: the automatic import applies "if and only if it is not imported
    // with an explicit import declaration", so an explicit `import Prelude (…)`
    // REPLACES the implicit one rather than adding to it.
    let mut explicit_prelude = false;
    for decl in &m.imports {
        // §5.3: the name is a module NAME, not a path. A module must exist —
        // an unresolvable one is an error, never a silent skip.
        let Some(target) = env.module_named(&decl.module) else {
            return Err(CompileError::Type {
                msg: format!(
                    "import of unknown module `{}` (§5.3: the imported module must exist)",
                    decl.module
                ),
                span: decl.span,
            });
        };
        // `Compiler` IS INTERNAL: a user module cannot import it.
        //
        // It owns every primitive the Prelude is written over (`__gcd`,
        // `__integer_magnitude_bytes`, the arithmetic kernels) and the seeded
        // shapes. Those are not a library — they are the compiler's own
        // vocabulary, and §5.2 keeps them out of reach precisely because a
        // module can only name what it IMPORTED and the Prelude re-exports
        // nothing `__`-prefixed.
        //
        // An import edge defeats that: measured, `import Compiler` COMPILED and
        // every kernel became a name a program could call. The export list is
        // not the answer either — `Compiler` declares them as ordinary
        // top-level bindings, so hiding them from the list would also hide them
        // from `prelude`, which is written over the same names.
        //
        // The rule is therefore about WHO MAY IMPORT, not about what is
        // exported: the compiler's own modules (`prelude`, `primitives`,
        // `Rill`, `Data.*`) reach it through
        // `builtin_dependencies`/`compiler_modules`, and a user module cannot
        // ask for it at all.
        // EVERY `RLC.*` MODULE, not just `Compiler`.
        //
        // MEASURED before this was generalised: `import RLC.base` was refused
        // while `import RLC.prim` and `import RLC.Internal.ST` COMPILED — the
        // check named one module, so the other two were ordinary importable
        // names. That is exactly the hole the comment above describes: an
        // import edge makes the compiler's own vocabulary a thing a program can
        // call, and `RLC.prim` hands out `State#`/`Int#`.
        //
        // WHAT A PROGRAM GETS INSTEAD: the Prelude. §5.6.1 makes it the one
        // automatically-imported module, so it is where rill re-exports what the
        // language is allowed to name — the role `Control.Monad.ST` and
        // `Data.STRef` play for GHC's `GHC.Internal.ST`. A name the Prelude does
        // NOT re-export is therefore not reachable at all, which is the point.
        if !env.is_importable_module(&decl.module) {
            return Err(CompileError::Type {
                msg: format!(
                    "`{}` is an internal module and cannot be imported; what the \
                     language allows is re-exported through the Prelude",
                    decl.module
                ),
                span: decl.span,
            });
        }
        if decl.module == "Prelude" {
            explicit_prelude = true;
        }
        env.add_import(main_module, target);
        // The SPEC (§5.3.1) is recorded on the edge, not applied here: which
        // names an edge lets through is a question `resolve` answers, because
        // only it knows what the exporting module exports.
        env.set_import_spec(main_module, target, decl.spec.clone());
    }
    if explicit_prelude {
        // §5.6.1 — the automatic import is suppressed by an explicit one. The
        // program's OWN import decides what it sees; leaving the implicit edge
        // would make `import Prelude (a)` bring every Prelude name in.
        for name in ["Prelude"] {
            if let Some(id) = env.module_named(name) {
                env.remove_import(main_module, id);
            }
        }
        // …and re-add the ones the program named, WITH their spec: the removal
        // above drops the edge's spec too, so re-adding without it would
        // silently turn `import Prelude (show)` into "import everything".
        for decl in &m.imports {
            if let Some(target) = env.module_named(&decl.module) {
                env.add_import(main_module, target);
                env.set_import_spec(main_module, target, decl.spec.clone());
            }
        }
    }
    // The program module's BODIES: what `Main` itself declares.
    //
    // A `deriving` clause is read from the DECLARATION, so the declaration has
    // to be reachable from the module that wrote it — the same ownership the
    // symbols table records, applied to the declaration itself.
    for d in user_decls.iter_mut() {
        d.set_module(main_module);
    }
    // REGISTERED BY THE SAME FUNCTION THAT REGISTERS THE PRELUDE.
    //
    // `import_module` owns the whole sequence — desugar the `Equations` form,
    // register (synonyms/newtypes → data type NAMES → typeclasses/instances →
    // data type bodies), check every type position's kind, check every instance
    // head — and `DeclTrust::User` only turns a failure into a returned error
    // instead of a panic. Nothing about *how* a declaration is registered
    // depends on who wrote it: Haskell 2010 §5 defines a module by what it
    // declares, so the Prelude and `Main` take one path.
    let mut user_decls = crate::types::ty::import_module(
        &mut env,
        main_module,
        user_decls,
        crate::types::ty::DeclTrust::User,
    )?;
    if let Some(module) = env.modules.get_mut(&main_module) {
        module.bodies = user_decls.clone();
    }
    // EVERY Prelude scheme is exposed. A user declaration of the same name does
    // not displace it: both bindings exist, and the resolver reports the
    // ambiguity when the name is used (rule 2).
    // The Prelude's span→type record is NOT collected here: it went onto the
    // Prelude's own module when that module was typed, which is where
    // `TypeEnv::value_ty_at`'s import walk reads it. A second flat copy existed
    // only to fill the (now deleted) `TypedModule::value_tys`.
    let prelude_schemes: Vec<(String, Scheme, Option<Expr>)> =
        prelude_out.map(|out| out.schemes).unwrap_or_default();
    // OWNERSHIP WAS RECORDED BEFORE THIS PASS — by [`infer_module`], which
    // adopts the whole unit — so there is nothing left to stamp here. The
    // `<module>.<name>` identity (Haskell 2010 §5.5.2) is already on every
    // declaration and every reference.

    // Reject recursive data types / newtypes — STRICT MODE ONLY.
    //
    // A recursive `data` is legal Haskell 2010 and GHC 9.10.3 accepts it; the
    // ban is a property of Strict mode's eager representation (a self-
    // referential type would materialise an unbounded arena subtree and defeat
    // the capacity bound), not of the language. Complete mode represents it
    // lazily, so it skips the check — exactly as `check_recursion` below is
    // skipped there for the same reason.
    // THE POLICY, for the same reason `check_recursion` below is: an eager
    // policy cannot represent a self-referential type, and a LAZY one can
    // whatever the mode is called.
    if !mode.policy().allow_cycles {
        env.check_acyclic()?;
    }

    // Reject recursive function definitions (v1's acyclic call contract): a
    // runtime dispatch chain must terminate, so the call stack is statically
    // bounded (see `check_recursion`). Complete mode lifts the ban: recursion
    // is supported via lazy thunks (bottom at runtime for a divergent decl).
    //
    // THE SCOPE IS THE MODULE, not a list beside it: `own_bodies(main_module)`
    // is exactly what the program declares — Haskell 2010 §5 defines a module by
    // its declarations. The Prelude is trusted library code and may declare
    // recursive helpers (the lazy list producer `from`), so it is out of scope
    // by being in ANOTHER module rather than by being filtered out of one flat
    // list. A user definition that shadows a Prelude name is still this module's
    // declaration, so its recursion is still rejected.
    //
    // A declaration the module cannot reach from its entry is still checked:
    // §4.5 makes the check a property of the DECLARATION GROUP, and Strict
    // mode's bound is a guarantee about the compiled artifact, not about one
    // execution path through it. `compile_eval` is the proof — it runs a marker
    // that is not `main`, so "unreachable" is a property of the CALLER.
    // THE POLICY DECIDES, not the mode's spelling.
    //
    // `EvalPolicy::allow_cycles` is what the evaluator actually reads (and half
    // the points in `mode.rs` say so: "The two flags are what lowering actually
    // asks about; `Mode` is only the surface spelling"). Asking `mode ==
    // Mode::Realtime` instead made the recursion ban a property of the ENUM
    // VARIANT rather than of the contract, so any future policy that allowed
    // cycles while keeping eager calls — the very combination `mode.rs` names as
    // the reason the flags are separate — would still have been rejected here.
    if !mode.policy().allow_cycles {
        check_recursion(&user_decls)?;
    }

    // Derive `Eq`/`Ord` instances for every concrete data type (user + builtin)
    // and the scalar leaves, keeping any user-written instances intact.
    env.derive_eq_ord();

    // `Functor`/`Applicative`/`Monad` are EXPLICIT: a user `instance Monad T`
    // with no `instance Applicative T` is an error, exactly as in GHC 9.10.3
    // (`No instance for 'Applicative T' arising from the superclasses`). rill
    // used to synthesise them, which gave one pair two sources of truth.
    env.require_user_superclass_instances(&user_decls, main_module)?;

    // ONE context for this module, built by the constructor that owns the
    // fresh-vs-accumulated split. The Prelude's schemes were typed above
    // (against the builtin env, before user `data` shadowed any builtin record)
    // and are seeded here; the list is empty today (see the note on the removed
    // Buffer-arrow combinators).
    //
    // Every Prelude scheme is seeded. A user declaration of one of these names
    // keeps its own binding too; the two coexist, and the ambiguity is reported
    // when the name is used.
    // The ENTRY is the module's exported runnable value (Haskell 2010 §5.1).
    // `Main`'s is `main`; a library module has none, and `compile_eval` passes
    // its own marker. Its `IO t` contract is applied at the DECLARATION (see
    // `infer_decl_body`), not checked after compilation.
    // THE MODULE CONTRACT (Haskell 2010 §5.1). It belongs to the MODULE named
    // `Main` — not to the identifier `main`:
    //
    //     module Test where main = 0.0   →  main :: Double          (accepted)
    //     module Main where main = 0.0   →  No instance for Fractional (IO t0)
    //
    // A source with NO header is `Main` (GHC 9.10.3 measures that: a headerless
    // file compiles as `Main` and its `main` gets `IO t`). So the ordinary
    // program — which writes no header — keeps the contract, while a test or
    // library module that names itself something else does not.
    // The contract is the MODULE's (`module Main`), and GHC 9.10.3 measures both
    // directions: `module Test where main = 0.0` is accepted (`main :: Double`),
    // `module Main where main = 0.0` is `No instance for 'Fractional (IO t0)'`,
    // and a headerless file IS `Main`.
    // The contract is the MODULE's (`module Main`), and GHC 9.10.3 measures both
    // directions: `module Test where main = 0.0` is accepted (`main :: Double`),
    // `module Main where main = 0.0` is `No instance for 'Fractional (IO t0)'`,
    // and a headerless file IS `Main`.
    //
    // A VALUE surface is not a program: `compile_eval` appends its own
    // `__rill_eval` marker and evaluates THAT, so the module declares no
    // `Main` entry and `main` there is an ordinary binding (its own docs say
    // so). The marker's presence is the difference, and it needs no extra
    // parameter — the entry a caller treats as the program IS visible in the
    // declaration list.
    let is_main_module = is_main_module_name(&module_name);
    let mut ctx = Ctx::for_module(
        std::rc::Rc::new(env),
        main_module,
        mode,
        &prelude_schemes,
        0,
    );
    // §4.5.1: run the module's declaration groups in DEPENDENCY order, then
    // close the module — discharge the constraints unification left, default the
    // rest (§4.5.5 Rule 2, at module completion), and re-resolve the schemes over
    // that answer. That whole sequence IS `infer_module_into`; it was open-coded
    // here as a second copy, and the two could drift. One implementation.
    infer_module_into(&mut ctx, &user_decls)?;

    // Validate instance method bodies even when the instance is never called:
    // each body must infer to a single value channel with its parameter bound
    // to a value of the instance's bound type. This catches garbage bodies
    // (signal expressions, unknown identifiers, recursive methods) at compile
    // time rather than leaving them to rot silently.
    if std::env::var("ZNOVAL").is_err() {
        validate_instances(&mut ctx)?;
    }

    // The CAFs and λ-parameter types of every definition this module can see.
    //
    // `ctx.decls` IS that set: `Ctx::for_module` seeds it with every earlier
    // module's schemes, and the current module's own definitions are added as it
    // is inferred — so walking the seeds is walking the visible definitions. The
    // former `env.visible_bodies(module)` built the same list by scanning the
    // import graph for `Vec<Decl>` COPIES, and every field read from those
    // copies (`name`, `body`) is already on the scheme.

    // `literal_types` reads only `subst`/`literal_vars`, so compute it BEFORE
    // `ctx.env` is moved out: the env is the largest field `Ctx` holds, and
    // cloning it here would copy the whole type environment once per compile.
    // A LITERAL BELONGS TO THE MODULE WHOSE TEXT HOLDS ITS SPAN.
    //
    // `literal_tys` is one flat map for the whole program, because lowering has
    // one. The ANSWER, though, is per-source-text: a span names exactly one
    // module's characters, so the module that WROTE the literal is the authority
    // and a caller that inlines the body must not restate it.
    //
    // MEASURED, and the whole defect: `main = length [1.0, 2.0]` typed
    // `Data.Foldable`'s `0`/`1` as `Int` (variable 152), then `Main` inlined
    // `length` and typed the SAME spans again (variable 47, `Num a`). The map
    // was built from `ctx` — the LAST module's context — so `Main`'s `Integer`
    // default won and `length` answered `Integer` where §9.1 says `Int`.
    //
    // So each module publishes what it typed (`ModuleInfo::literal_tys`), and a
    // span already answered by the module that owns it is not overwritten.
    let mut literal_tys: HashMap<(usize, usize), ValueTy> = HashMap::new();
    {
        let mut ids: Vec<crate::types::ty::ModuleId> = ctx.env.modules.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(module) = ctx.env.modules.get(&id) {
                for (span, ty) in module.literal_tys.iter() {
                    literal_tys.insert(*span, ty.clone());
                }
            }
        }
    }
    // THIS module's own answers, for the spans ITS text holds. A span it merely
    // typed through an inlined body belongs to the module that wrote it, and
    // that module has already answered above.
    let owned: HashSet<(usize, usize)> = ctx
        .env
        .modules
        .get(&ctx.module)
        .map(|m| m.literal_tys.keys().copied().collect())
        .unwrap_or_default();
    for (span, ty) in literal_types(&ctx) {
        if owned.contains(&span) || !literal_tys.contains_key(&span) {
            literal_tys.insert(span, ty);
        }
    }
    // The module's SURFACE, on the module. §5.2: a header with no export list
    // exports every declaration the module holds, and `Main`'s list is its entry
    // — `main` — because §5.1 makes that the program's runnable action. Writing
    // it here (rather than leaving it for lowering to guess) is what keeps
    // "which names may a runner select?" a property of the module.
    let m = {
        let mut p = m.clone();
        if p.exports.is_none() {
            // Haskell 2010 §5.1 spells the ABBREVIATED form — no header at all
            // — as `module Main(main) where`, so it exports `main` alone.
            // A header WITHOUT a list (`module Main where`) is an ordinary
            // module under §5.2 and exports EVERY declaration it holds; `main`
            // being the entry does not narrow its surface. Measured: both
            // spellings came out as `["main"]`, so `module Main where helper =
            // …` made `helper` unreachable.
            let headerless = m.module.is_none();
            let _ = is_main_module;
            p.exports = Some(if headerless {
                Some("main".to_string())
                    .filter(|n| user_decls.iter().any(|d| d.name() == n))
                    .into_iter()
                    .collect()
            } else {
                user_decls
                    .iter()
                    .filter(|d| !d.is_type_declaration())
                    .map(|d| d.name().to_string())
                    .collect()
            });
        }
        p
    };
    // EVERY visible definition's scheme: the compiler modules' first, the
    // program's after, so the program's own body wins a name it shares. The
    // merged list used to supply this by concatenation; the schemes come from
    // the modules that own them.
    let mut all_schemes: HashMap<String, Scheme> = HashMap::new();
    for (name, scheme, _body) in &prelude_schemes {
        all_schemes.insert(name.clone(), scheme.clone());
    }
    for (name, scheme) in ctx.decls.iter() {
        all_schemes.insert(name.clone(), scheme.clone());
    }
    // The PROGRAM's entries live on ITS module, beside its bodies: a reader
    // reaches them the way it reaches the Prelude's (`value_ty_at`'s import
    // walk), and nothing is special-cased by "is this the prelude".
    // MOVE THE ENVIRONMENT OUT, not a copy: `Ctx` may share it with contexts
    // built during this pass (each one only bumps the count), so the unwrap
    // succeeds whenever this context is the last holder — and falls back to a
    // single copy otherwise. The previous shape moved it directly because `Ctx`
    // owned it; sharing is what lets a request RE-ENTER typing, so the move can
    // no longer be total.
    // The deferred demands, resolved NOW: the substitution is final, so a
    // component the literals' defaulting solved is part of the record.
    resolve_deferred_demands(&mut ctx);
    let mut env = std::rc::Rc::try_unwrap(ctx.env).unwrap_or_else(|rc| (*rc).clone());
    let own_schemes: Vec<(String, Scheme)> = ctx
        .decls
        .iter()
        .map(|(n, s)| (n.clone(), s.clone()))
        .collect();
    if let Some(m) = env.modules.get_mut(&ctx.module) {
        m.value_tys = ctx.value_tys.clone();
        fill_module_values(m, &own_schemes);
    }
    // The recorded dictionary evidence leaves inference SUBSTITUTED.
    //
    // A selection is recorded where the call is typed, which is often BEFORE the
    // variable it names is solved: measured, `(1 % 2) == (2 % 4)` records
    // `Eq (47,48) = Ratio Var(64)` while the same pass later solves
    // `Var(64) := Integer`. Lowering has no substitution of its own; it reads the
    // record and takes it literally, so the un-substituted `Ratio Var(64)` made
    // it re-derive the instance from a type it could not resolve, and the run
    // faulted on an unbound operand (`Eq Double` selected over `Ratio` values).
    //
    // Applying the final substitution HERE is the one place that fixes every
    // record at once, instead of teaching each reader to resolve what it finds.
    // A record that still mentions a variable after this genuinely has no
    // solution — that is a different defect, and leaving it visible is right.
    let dict_selections: Vec<DictSelection> = ctx
        .dict_selections
        .iter()
        .map(|s| DictSelection {
            span: s.span,
            class: s.class.clone(),
            evidence: ctx.subst.resolve_value(&s.evidence),
        })
        .collect();
    Ok(TypedModule {
        ast: m.clone(),
        module: ctx.module,
        main_decls: user_decls,
        decl_schemes: all_schemes,
        type_env: env,
        mode,
        dict_selections,
        // THE PROGRAM's demands only. A compiler module's `residual` names ITS
        // own body's variables, and those are not mentions by the program:
        // passing them on made `plan` try to build dictionaries for `Var(15)`
        // (measured: every gap read "no instance of `Ix` is registered for
        // `Var(15)`"). A demand is a property of the module that MAKES it.
        literal_tys,
        literal_instances: ctx.literal_instances.clone(),
        // Whatever defaulting could NOT settle. Inference has already tried
        // section 4.3.4's rule at the group's close and at the program's, so
        // every entry here is a variable no candidate satisfies — which is
        // exactly the case lowering must report instead of inventing a type.
        open_constraints: ctx
            .residual
            .iter()
            .filter_map(|r| match ctx.subst.resolve_value(&ValueTy::Var(r.var)) {
                ValueTy::Var(v) | ValueTy::TyConVar(v) => Some((r.class.clone(), v, r.span)),
                _ => None,
            })
            .collect(),
    })
}

/// Fill ONE module's name table: every name it answers, with its scheme STAGE.
///
/// Shared by EVERY module the compiler types — the Prelude, the compiler's own
/// modules and the program — because a module is a module: the Prelude's
/// `otherwise` must be answerable exactly like a program's `otherwise`, and a
/// table filled for one module but not another makes `is_caf` (and every other
/// name query) disagree depending on which module is asked.
///
/// `schemes` is that module's own finished schemes: `Ctx::decls` when the module
/// was just typed, `ModuleOut::schemes` when it was typed in an earlier pass.
/// The scheme a `Decl::Builtin` declares, keyed by its name.
pub(crate) fn builtin_scheme_for(
    env: &crate::types::ty::TypeEnv,
    module: crate::types::ty::ModuleId,
    name: &str,
    sig: &crate::ast::TypeExpr,
) -> Option<(String, Scheme)> {
    let mut vars: Vec<TypeVarId> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let vty = builtin_sig_vty(env, module, sig, &mut vars, &mut seen)?;
    Some((
        name.to_string(),
        Scheme {
            lam_count: sig.arg_types().len(),
            wrote_params: true,
            vars,
            constraints: Vec::new(),
            ty: ArrowTy { vty },
            body: None,
        },
    ))
}

/// One `TypeExpr` of a declared builtin signature → the `ValueTy` it denotes.
///
/// A FREE lower-case name is implicitly quantified (Haskell 2010 §4.1.2): ONE
/// variable per SPELLING, so `[a] -> a` links its two occurrences — which is
/// what makes `cons : a -> List a -> List a` demand one element type.
fn builtin_sig_vty(
    env: &crate::types::ty::TypeEnv,
    owner: crate::types::ty::ModuleId,
    te: &crate::ast::TypeExpr,
    vars: &mut Vec<TypeVarId>,
    seen: &mut HashMap<String, usize>,
) -> Option<ValueTy> {
    use crate::ast::TypeExpr;
    match te {
        TypeExpr::TName(n) => {
            if let Some(v) = env.vty_of_name_in(n, owner) {
                return Some(v);
            }
            if !n
                .chars()
                .next()
                .is_some_and(|c| c.is_lowercase() || c == '_')
            {
                return None;
            }
            let idx = *seen.entry(n.clone()).or_insert_with(|| {
                let v = vars.len() as TypeVarId;
                vars.push(v);
                vars.len() - 1
            });
            Some(ValueTy::Var(vars[idx]))
        }
        TypeExpr::TApp(head, args) => {
            let (head, args) = env.expand_alias_head(head, args.clone());
            let targs: Option<Vec<ValueTy>> = args
                .iter()
                .map(|a| builtin_sig_vty(env, owner, a, vars, seen))
                .collect();
            Some(env.ctor_application(&head, targs?))
        }
        TypeExpr::TFunc(args, ret) => {
            let targs: Option<Vec<ValueTy>> = args
                .iter()
                .map(|a| builtin_sig_vty(env, owner, a, vars, seen))
                .collect();
            let r = builtin_sig_vty(env, owner, ret, vars, seen)?;
            Some(nest_thunk(&targs?, r))
        }
        TypeExpr::TForall(bound, inner) => {
            // A builtin signature's forall is an outer/implicit quantifier
            // when it appears at the root or direct under an arrow spine:
            // every bound name gets one variable per spelling, shared across
            // the whole signature. A `Constrained` directly under the forall
            // is transparent here (builtin signatures are unconstrained in
            // the value-type layer today). A nested `forall` (the argument of
            // `runST`/`runSTArray`) is a `ValueTy::Forall` polytype created by
            // `instantiate_builtin_sig_vty_inner`.
            for b in bound {
                seen.entry(b.clone()).or_insert_with(|| {
                    let v = vars.len() as TypeVarId;
                    vars.push(v);
                    vars.len() - 1
                });
            }
            builtin_sig_vty(env, owner, inner, vars, seen)
        }
        TypeExpr::TConstrained(_, inner) => builtin_sig_vty(env, owner, inner, vars, seen),
        TypeExpr::TUnboxedTuple1(a) => Some(ValueTy::UnboxedTuple1(Box::new(builtin_sig_vty(
            env, owner, a, vars, seen,
        )?))),
        TypeExpr::TUnboxedTuple2(a, b) => Some(ValueTy::UnboxedTuple2(
            Box::new(builtin_sig_vty(env, owner, a, vars, seen)?),
            Box::new(builtin_sig_vty(env, owner, b, vars, seen)?),
        )),
        TypeExpr::TUnboxedTuple3(a, b, c) => Some(ValueTy::UnboxedTuple3(
            Box::new(builtin_sig_vty(env, owner, a, vars, seen)?),
            Box::new(builtin_sig_vty(env, owner, b, vars, seen)?),
            Box::new(builtin_sig_vty(env, owner, c, vars, seen)?),
        )),
    }
}

/// Put each builtin's derived scheme into its OWNER's table.
pub(crate) fn fill_module_values_builtin(
    module: &mut crate::types::ty::ModuleInfo,
    schemes: &[(String, Scheme)],
) {
    for (name, scheme) in schemes {
        let key = (name.clone(), crate::types::ty::NameSpace::Var);
        if module.values.contains_key(&key) {
            continue;
        }
        let Some(idx) = module.bodies.iter().position(|d| d.name() == name) else {
            continue;
        };
        module.values.insert(
            key,
            ValueDecl::new(
                idx,
                SchemeState::Final {
                    scheme: scheme.clone(),
                    explicit: true,
                },
            ),
        );
    }
}

fn fill_module_values(module: &mut crate::types::ty::ModuleInfo, schemes: &[(String, Scheme)]) {
    let bodies = &module.bodies;
    let value_scheme = |name: &str| -> Option<(usize, Scheme)> {
        let idx = bodies.iter().position(|d| {
            matches!(
                d,
                Decl::Data { .. }
                    | Decl::Newtype { .. }
                    | Decl::TypeAlias { .. }
                    | Decl::Abstract { .. }
                    | Decl::Class { .. }
            ) && d.name() == name
        });
        let scheme = schemes
            .iter()
            .find(|(n, _)| n.as_str() == name)
            .map(|(_, s)| s.clone());
        match (idx, scheme) {
            (Some(i), Some(s)) => Some((i, s)),
            _ => None,
        }
    };
    // An ordinary binding: its declaration is its own `Eval`/`Foreign`/…
    for (name, scheme) in schemes {
        if module.values.contains_key(&(name.clone(), NameSpace::Var)) {
            continue;
        }
        let Some(idx) = bodies.iter().position(|d| d.name() == name) else {
            continue;
        };
        let explicit = bodies.get(idx).map(|d| d.sig().is_some()).unwrap_or(false);
        module.values.insert(
            (name.clone(), NameSpace::Var),
            ValueDecl::new(
                idx,
                SchemeState::Final {
                    scheme: scheme.clone(),
                    explicit,
                },
            ),
        );
    }
    // Every TYPE-space declaration answers a KIND (§4.1.1).
    for (i, d) in bodies.iter().enumerate() {
        let (name, arity) = match d {
            Decl::Data { name, tyvars, .. } | Decl::Abstract { name, tyvars, .. } => {
                (name, tyvars.len())
            }
            Decl::Newtype { name, tyvars, .. } => (name, tyvars.len()),
            Decl::TypeAlias { name, .. } => (name, 0),
            Decl::Class { name, .. } => (name, 1),
            _ => continue,
        };
        module.values.insert(
            (name.clone(), NameSpace::TyCon),
            ValueDecl::new(i, SchemeState::Kind(Kind::of_arity(arity))),
        );
    }
    // A CONSTRUCTOR name points at its `data`/`newtype` declaration.
    for (i, d) in bodies.iter().enumerate() {
        let ctors: Vec<&str> = match d {
            Decl::Data { ctors, .. } => ctors.iter().map(|c| c.name.as_str()).collect(),
            Decl::Newtype { ctor, .. } => vec![ctor.as_str()],
            _ => continue,
        };
        for cname in ctors {
            let Some((_, scheme)) = value_scheme(cname) else {
                continue;
            };
            module.values.insert(
                (cname.to_string(), NameSpace::Var),
                ValueDecl::new(
                    i,
                    SchemeState::Final {
                        scheme,
                        explicit: true,
                    },
                ),
            );
        }
    }
}

/// The type each literal's `fromInteger`/`fromRational` finally produced, read
/// from the substitution after stages 2 and 3 have run.
///
/// A literal whose variable is STILL unresolved here is one no stage could
/// decide — a polymorphic position (`f :: Num a => a; f = 1`) whose dictionary
/// is the caller's. It records nothing, so lowering keeps the position's own
/// expected type, which is the caller's instantiation.
fn literal_types(ctx: &Ctx) -> HashMap<(usize, usize), ValueTy> {
    let mut out = HashMap::new();
    for (span, id) in &ctx.literal_vars {
        let ty = ctx.subst.resolve_value(&ValueTy::Var(*id));
        if !matches!(ty, ValueTy::Var(_) | ValueTy::TyConVar(_)) {
            out.insert(*span, ty);
        }
    }
    out
}

/// The definition's HEAD parameters, in source order, BORROWED from its body's
/// leading λ-nest.
///
/// Haskell 2010 §4.4.3.1: `f x y = e` IS `f = \x -> \y -> e`, and
/// `Parser::parse_equations` performs exactly that rewrite — so a definition's
/// parameters ARE its body's leading λ-nest. There is no second list to build:
/// a lambda binds ONE parameter, so each level is one node and walking the chain
/// yields the parameters.
///
/// A READ-ONLY VIEW, deliberately. The predecessor of this function peeled the
/// nest into an owned `Vec<Param>` plus a bare body, and every caller that
/// wanted the inner chain back had to re-wrap it
/// (`Param::lambda_wrap(&params[1..], body)`) — destroying the nest and
/// rebuilding it. Since a level's `body` IS the remaining nest, that
/// reconstruction is just `head.body`, so nothing here needs to own anything.
pub(crate) fn decl_head_params(decl: &Decl) -> Vec<&crate::ast::Param> {
    let mut out = Vec::new();
    let mut cur = decl.body();
    // Capped at the head arity: a λ BEYOND the signature's arguments is part of
    // a returned function (`f :: Double -> (Double -> Double); f = \x -> \y ->
    // …` binds ONE parameter), so it is not a parameter of this definition.
    let arity = decl_head_arity(decl);
    while out.len() < arity {
        match cur {
            Expr::Lambda { param, body, .. } => {
                out.push(param.as_ref());
                cur = body;
            }
            _ => break,
        }
    }
    out
}

/// The definition's body with its HEAD λ-nest removed — the expression the body
/// binds, borrowed.
///
/// The counterpart of [`decl_head_params`] for consumers that lower or infer the
/// body itself. The remaining levels need no rebuild either: this is simply the
/// innermost λ's `body`.
pub(crate) fn decl_head_body(decl: &Decl) -> &Expr {
    let mut cur = decl.body();
    let mut peeled = 0;
    let arity = decl_head_arity(decl);
    while peeled < arity {
        match cur {
            Expr::Lambda { body, .. } => {
                cur = body;
                peeled += 1;
            }
            _ => break,
        }
    }
    cur
}

/// The number of λ-parameters a definition's SCHEME advertises: the same ONE
/// arity as [`decl_head_arity`].
///
/// There is no second notion. A scheme's `lam_count` and the definition's head
/// parameters describe one fact (Haskell 2010 §4.4.3.1), so a caller can read
/// either without the two disagreeing.
pub(crate) fn decl_scheme_arity(decl: &Decl) -> usize {
    decl_head_arity(decl)
}

/// The number of λs in a definition's HEAD — the parameters it binds, as opposed
/// to a λ-nest the body RETURNS.
///
/// Arity is a property of the body (Haskell 2010 §4.4.3.1), so an unannotated
/// definition's head arity is its body's λ-nest depth. A `::` signature caps it:
/// `f :: Double -> (Double -> Double); f = \x -> \y -> …` binds ONE parameter
/// and returns a function.
pub(crate) fn decl_head_arity(decl: &Decl) -> usize {
    match decl.sig() {
        Some(sig) => sig.arg_count().min(decl.arity()),
        None => decl.arity(),
    }
}

/// A definition body's inferred type, plus the signature argument types its
/// λ-parameters were bound to (empty when the definition is unannotated).
///
/// [`decl_scheme`] reuses the EXACT types the body was checked against:
/// re-converting the signature would allocate fresh variables and lose the
/// sharing between a parameter and the result (`f x :: a -> a = x`).
struct DefBodyTy {
    /// The inferred body type.
    ty: ArrowTy,
    /// Signature argument types used for the λ-parameters, if any.
    sig_params: Vec<ValueTy>,
    /// The signature's declared RESULT in the SAME conversion `sig_params` came
    /// from. A constrained definition's scheme is built from the signature, and
    /// re-converting it there allocated FRESH variables for its type variables —
    /// so `h :: Num b => b` had one `b` in the body (where its literal's `Num`
    /// demand lived) and a different `b` in the scheme. Two spellings of one
    /// variable: the body's demand was defaulted to `Integer` while the scheme
    /// stayed quantified.
    sig_ret: Option<ValueTy>,
    /// Signature type-variable NAME → the variable id that conversion produced.
    sig_vars: HashMap<String, ValueTy>,
    /// Recovered λ-parameter types from the value-track retry, if any: empty
    /// when the first attempt typed the body (with signature types or the
    /// scalar default). [`decl_scheme`] prefers these over the `Double`
    /// fallback so a signature-less decl's scheme carries its structured
    /// parameters (`first p = p.x` → `p : Point`) instead of flattening them.
    lambda_param_tys: Vec<ValueTy>,
}

/// λ-parameters are bound as signal channels first. When that fails and the
/// definition has λ-parameters, retry with the parameters bound as VALUE
/// channels (fresh unresolved value types): a value function's λ-parameter
/// (`first p = p.x`) has no signal meaning, so its body only typechecks when
/// the parameter is a value. The failed attempt's substitution and fresh-var
/// counter are rolled back so the retry starts from a clean context. A decl
/// The signature's declared context, as GIVEN witnesses with the ids the
/// signature conversion gave their variables.
///
/// A constraint whose variable the substitution already pinned CONCRETE
/// (`Ix Int => …`) needs no dictionary — it is discharged by that instance — and
/// one the signature does not mention at all is ambiguous; both are skipped,
/// mirroring [`scheme_constraints`].
fn decl_given_constraints(
    ctx: &Ctx,
    sig: &crate::ast::TypeExpr,
    vars: &HashMap<String, ValueTy>,
) -> Result<Vec<GivenVar>, CompileError> {
    let mut given: Vec<GivenVar> = Vec::new();
    for (class, var) in sig_constraints(sig) {
        if is_declared_type_name(&ctx.env, var) {
            continue;
        }
        // A class variable is a TYPE VARIABLE whatever the class's arity: `m` in
        // `Monad m => m a` has kind `* -> *`, `a` in `Eq a` has kind `*`, and
        // Haskell 2010 §4.1.2 draws no distinction between them (`Maybe`, `W m`,
        // `Kleisli m` are all things `m` can BE). `conv` records the
        // higher-kinded one as `TyConApp(m, args)` / `TyConVar(m)`, so its id is
        // available for both arities. Using `None` here made `abstract_ty()`
        // return `Con("m", [])` — the NAME used as a concrete constructor — and
        // `m Double` could never unify with `Maybe Double`.
        let resolved = vars.get(var).map(|t| ctx.subst.resolve_value(t));
        let id = match &resolved {
            Some(ValueTy::Var(v)) | Some(ValueTy::TyConVar(v)) => Some(*v),
            Some(ValueTy::TyConApp(v, _)) => Some(*v),
            // Solved to a concrete type: already discharged by that instance, so
            // no dictionary parameter is needed.
            Some(_) => continue,
            // The signature never mentions the variable.
            None => continue,
        };
        let Some(ty) = resolved else { continue };
        given.push(GivenVar {
            class: class.clone(),
            name: var.clone(),
            ty,
            id,
        });
    }
    Ok(given)
}

/// with no λ-parameters that fails is genuinely broken and errors.
/// Reject a TOP-LEVEL binding whose type is an unlifted primitive.
///
/// Measured on GHC 9.10.3 (`-fno-code`): `x = 42#` and `x :: Int#; x = 42#` are
/// both "Top-level bindings for unlifted types aren't allowed", while
/// `let y = 42# in …` and `(\y -> …) 42#` are accepted. A top-level binding is
/// a constant applicative form, i.e. a THUNK, and an unlifted value cannot be
/// the payload of a thunk — so this is a separate rule from the `*`-slot
/// levity mismatch, and it lives at the declaration site where the signature
/// is known.
///
/// Only a DECLARED unlifted result is rejected: a body that lowers to an
/// unlifted value with no signature is caught by the same check through the
/// inferred type below.
fn check_top_level_binding_levity(ctx: &mut Ctx, decl: &Decl) -> Result<(), CompileError> {
    let Some(sig) = decl.sig() else {
        return Ok(());
    };
    // Only a value binding (`x = 42#`), never a function (`f :: Int -> Int#` is
    // a function whose RESULT is unlifted, which GHC accepts).
    let (args, ret_te) = sig_func_parts(sig);
    if !args.is_empty() {
        return Ok(());
    }
    // The binding's own body names the site (a `Decl` carries no span of its
    // own; its expression does).
    ctx.env.require_lifted_type(ret_te, decl.body().span())?;
    Ok(())
}

fn infer_decl_body(ctx: &mut Ctx, decl: &Decl) -> Result<DefBodyTy, CompileError> {
    // ONE path. A class-constrained definition (`mk p v :: Ix i => Tuple2 i i -> …`)
    // and an unconstrained one differ in exactly two things, and both follow
    // from the context being NON-EMPTY (design §3.0):
    //
    //   * its class variables are GIVEN — assumed, not solved — so a method call
    //     in the body resolves against the incoming dictionary;
    //   * because they are assumed, the body's own demands on them must not be
    //     defaulted (stage 3 would specialize `indices a :: Ix i => …` to
    //     `[Integer]` inside its own body) and must not escape it.
    //
    // With an EMPTY context every line below is a no-op, which is why there is
    // one function rather than two: `infer_constrained_def_body` was this body
    // with a non-empty `given`, and keeping them apart meant a fix in one was
    // silently missing from the other (OD-55: `discharge_def_constraints` and
    // the signature's rigidity existed only on the constrained side).
    let constrained_sig = constrained_decl_sig(decl);
    // The parameters ARE the body's leading λ-nest (`f x = e` IS
    // `f = \x -> e`, Haskell 2010 §4.4.3.1), so no definition carries a second
    // parameter list and nothing has to be built to see them: both views above
    // borrow from the declaration.
    let params = decl_head_params(decl);
    let body = decl_head_body(decl);
    // Name this body for any diagnostic raised INSIDE it: a demand the body
    // itself raises (`(!)`'s `Ix` in `at a i = a ! i`) has no reference to
    // point at, so this is the only thing that can say where it came from.
    ctx.current_def.push(decl.name().to_string());
    let saved_locals = ctx.locals.clone();
    let saved_next = ctx.next.get();
    // The signature's declared context, as GIVEN witnesses. Empty for an
    // unconstrained definition, which is what makes every use below a no-op for
    // it.
    // The signature converted ONCE, for the givens, the λ-parameters and the
    // result alike: the class variable and the element variables must be the
    // SAME ids in the context, in the parameter types the body is typed against
    // and in the result type it is checked against.
    let decl_sig = decl.sig();
    let sig_conversion = match decl_sig {
        Some(sig) => Some(decl_sig_tys(ctx, sig)?),
        None => None,
    };
    let empty_vars: HashMap<String, ValueTy> = HashMap::new();
    let given = match (constrained_sig, decl_sig, sig_conversion.as_ref()) {
        (Some(sig), Some(_), Some((_, _, vars))) => decl_given_constraints(ctx, sig, vars)?,
        _ => {
            let _ = empty_vars;
            Vec::new()
        }
    };
    // A non-empty context means the body is typed ONCE under assumptions, so the
    // residual store is saved and restored around it and only the demands that
    // are NOT on a given variable travel out.
    // A SIGNED declaration's demands are judged against its own context — and a
    // signature with NO context (`x :: a`) has to be judged too, because every
    // demand it makes is then unsupplied. Saving only when `given` was non-empty
    // let such a declaration's demands travel out, where stage 3 defaulted
    // their variable and the signature was silently contradicted.
    let saved_residual = decl_sig
        .is_some()
        .then(|| std::mem::take(&mut ctx.residual));
    let saved_given = ctx.given.clone();
    // Restore the decls/decl_bodies too: a failed first attempt may leave stale
    // nested placeholder schemes in `ctx.decls`, so the retry's re-inference
    // would trip the `duplicate definition` guard. Note the empty-param path
    // restores `ctx.locals` by design — such decls capture the enclosing scope,
    // matching top-level semantics.
    let saved_decls = ctx.decls.clone();
    // A nested group (`let`/`where`) keeps the enclosing λ-parameters in scope:
    // a `where` definition may reference the declaration's parameters (Haskell
    // 2010 §4.4.3.3). A top-level group starts from an empty local scope.
    if ctx.nested_group_depth == 0 {
        ctx.locals.clear();
    }
    // Signature-driven parameter typing: a definition annotated `:: Double ->
    // List a -> …` binds its λ-parameters to the signature's argument types
    // (shared type variables become fresh unification vars), instead of the
    // scalar `Double` default. The effective parameter list is the signature's
    // arity capped by the body's λ-nest depth (Haskell 2010 §4.4.3.1).
    //
    // The signature's RESULT is the body's expected type for the same reason a
    // nullary binding's is: `f :: Double -> Double; f p = 5` is well typed
    // because the literal's representation comes from the declared result
    // (Haskell 2010 §6.4.1 `fromInteger`), and inferring the body with no
    // expected type made it an `Int` and rejected the declaration.
    // The signature's variables are recorded with their PROVENANCE — this
    // definition plus the letter written — so the unifier can tell "the same
    // variable" from "two different variables of one signature" (Haskell 2010
    // §4.4.1.2). `saved_rigid` restores the map after this body, so a prelude
    // definition's letters never leak into a later definition's judgement.
    // Snapshot the OUTER provenance, then mark this definition's own letters on
    // top of it. The entries must survive into the value-track RETRY below
    // (`ctx.subst = saved_subst.clone()`), which is why `saved_subst` is taken
    // AFTER the signature conversion — taking it earlier gave the retry an empty
    // `rigid_name`, so `f :: a -> b -> c; f x y = x` was rejected on the first
    // attempt and then silently accepted by the retry.
    let saved_rigid = ctx.subst.rigid_name.clone();
    let sig_tys: Option<(Vec<ValueTy>, ValueTy)> = match &sig_conversion {
        Some((param_tys, ret_ty, vars)) => {
            for (letter, t) in vars.iter() {
                if let ValueTy::Var(v) | ValueTy::TyConVar(v) = t {
                    ctx.subst
                        .rigid_name
                        .insert(*v, (decl.name().to_string(), letter.clone()));
                }
            }
            // The signature is the body's contract at EVERY arity, not only when
            // the counts happen to agree. Agreeing counts bind the parameters
            // one-to-one (below); a body with FEWER λs than the signature has
            // arguments is a PARTIAL definition that must still return the
            // remaining function — `f :: Int -> Int -> Int; f x = \y -> x` is
            // GHC-legal, and so is `f x = x` at that signature, which then fails
            // on the RESULT (`Int` where `Int -> Int` is declared). Discarding
            // the signature on a count mismatch made the latter COMPILE with a
            // signature it contradicts (measured against GHC 9.10.3).
            Some((param_tys.clone(), ret_ty.clone()))
        }
        None => None,
    };
    let sig_param_tys: Option<&Vec<ValueTy>> = sig_tys.as_ref().map(|(p, _)| p);
    // The λ-parameters this body BINDS take the signature's leading argument
    // types. The body's own result obligation is the signature with exactly
    // those arrows spent: a nullary body (`x :: Double; x = 2`) is checked
    // against the whole declared result, and a body that builds two of a
    // three-argument definition's λs is checked against the remaining
    // `Int -> Int`. That residue — not the final result — is what GHC 9.10.3
    // unifies the right-hand side with, and it is why an under-applied body is a
    // type error at its own arrow rather than at the definition's.
    // THE ENTRY CONTRACT (Haskell 2010 §5.1): `main :: IO t`.
    //
    // It is a property of the MODULE named `Main`, not of the identifier `main`
    // and not of the compilation. GHC 9.10.3 measures both directions:
    //
    //     module Test where main = 0.0   →  main :: Double           (accepted)
    //     module Main where main = 0.0   →  No instance for 'Fractional (IO t0)'
    //     (no header)                    →  compiled as `Main`
    //
    // So the test is the MODULE ID — `decl` belongs to `ctx.module`, and the
    // registry says what that module is called — exactly as the class-instance
    // and kind rules ask "which module declared this?".
    //
    // There is no entry NAME here, and deliberately so: `compile_eval` is not a
    // program at all (a value surface exports a probe, not an action), so
    // threading a name through compilation to switch this off would make an
    // internal marker a semantic control reachable from user source. The module
    // identity needs no such switch — `compile_eval` compiles `module Eval`,
    // which is simply not `Main`.
    //
    // Applied at the DECLARATION, so the value's own type is solved WITH this
    // expectation rather than checked after the fact. A signature the user wrote
    // still wins (they may declare `main :: IO ()` explicitly); this only fills
    // the case where they did not.
    let is_main_module = ctx
        .env
        .module_names
        .get(&ctx.module)
        .is_some_and(|m| m == "Main");
    let entry_expectation: Option<ValueTy> = match sig_tys.is_none() {
        true if is_main_module && decl.name() == "main" && params.is_empty() => {
            let payload = ctx.fresh_vty();
            Some(ValueTy::builtin_ty(&ctx.env, "IO", vec![payload]))
        }
        _ => None,
    };
    let sig_ret: Option<ValueTy> = entry_expectation.clone().or_else(|| {
        sig_tys.as_ref().map(|(param_tys, ret_ty)| {
            let spent = params.len().min(param_tys.len());
            // The residue is built as a NEST of one-argument thunks, because that is
            // the value model's ONE representation of a multi-parameter function
            // (Haskell 2010 §4.4.3.1: `f x y = e` IS `f = \x -> \y -> e`, so a
            // two-argument function is two thunks). Building it flat
            // (`Thunk([a, a], [a])`) compares two spellings of one type and rejects
            // the definition: `g :: Integral a => a -> a -> a; g = quot` measured
            //
            //     cannot unify Thunk([a], [Thunk([a], [a])]) with Thunk([a, a], [a])
            //
            // — the same type written the way the unapplied method reference writes
            // it versus the way a flattened scheme writes it.
            let mut ty = ret_ty.clone();
            for arg in param_tys.iter().skip(spent).rev() {
                ty = ValueTy::thunk(arg.clone(), ty);
            }
            ty
        })
    });
    ctx.given = given;
    for (i, p) in params.iter().enumerate() {
        // λ-parameters take the signature's declared type when annotated. An
        // unannotated parameter starts as a FRESH TYPE VARIABLE, not a `Double`
        // default: Haskell 2010 §4.1.2 infers `f x = x` as `a -> a`, and
        // generalizes `a` at the definition. A `Double` default would make the
        // scheme monomorphic, so the definition could never be applied at any
        // other type and a call-site argument check would reject valid
        // programs. The body's own demands still bind the variable (`x + 1.0`
        // binds it to `Double`, `length x` to `List a`), so a scalar definition
        // ends up exactly as concrete as before.
        let ty = match sig_param_tys.as_ref().and_then(|tys| tys.get(i).cloned()) {
            Some(t) => t,
            None => ctx.fresh_vty(),
        };
        ctx.locals
            .insert(p.name.clone(), ArrowTy::uniform(0, 1, ty));
    }
    // Taken AFTER the signature conversion so the value-track retry restores a
    // substitution that still carries this definition's rigid provenance.
    let saved_subst = ctx.subst.clone();
    // A SIGNED definition's body is checked against its declared context (§4.1.3);
    // an unsigned binding's context is inferred, so it is exempt.
    let saved_signed = ctx.in_signed_body;
    // A signed body's demands are judged against its declared context. The ENTRY
    // contract (`main :: IO t`, applied below when the user wrote no signature)
    // is a DECLARED type just the same — GHC 9.10.3 measures the consequence:
    // `module Main where main = 0.1` is `No instance for 'Fractional (IO t0)'`,
    // the SAME judgement an explicit `main :: IO ()` gets. Treating the entry
    // expectation as unsigned let the literal's `Fractional a` residual escape
    // the check, so `main = 0.1` was accepted where GHC rejects it.
    ctx.in_signed_body = decl.sig().is_some() || entry_expectation.is_some();
    let (result, lambda_param_tys) = match infer_expr_expected(ctx, &body, sig_ret.clone()) {
        Ok(t) => {
            // The body's result must BE the declared result (Haskell 2010
            // §4.4.1.2). This check CANNOT live in the `expected` type the body
            // is typed against: a mismatch there is swallowed by the retry
            // below (a failed first attempt is normal — the retry re-binds the
            // parameters as value channels), so `f :: a -> b -> c; f x y = x`
            // was rejected on the first attempt and then quietly accepted.
            //
            // Signature variables are RIGID while this body is checked, so
            // unifying the body's result with the declared one is exactly the
            // judgement GHC 9.10.3 makes: `c := a` is refused because `a` and
            // `c` are different declared types, while `a -> a -> a` and
            // `a -> b -> a` (body `x`) pass because the result IS the declared
            // variable.
            {
                if let Some(declared) = sig_ret.as_ref() {
                    if let Err(e) =
                        unify_value(&ctx.env, &t.vty, declared, &mut ctx.subst, body.span())
                    {
                        ctx.subst.rigid_name = saved_rigid.clone();
                        return Err(e);
                    }
                }
            }
            (
                Ok(t),
                // The parameter types the body was checked against, resolved
                // through the substitution: an unconstrained parameter stays a
                // structural `Var` (polymorphic), a constrained one is concrete.
                // `decl_scheme` lifts these into the definition's scheme.
                resolved_param_tys(ctx, &params),
            )
        }
        Err(_) => {
            ctx.subst = saved_subst.clone();
            ctx.decls = saved_decls.clone();
            ctx.locals.clear();
            for (i, p) in params.iter().enumerate() {
                // The retry changes the parameter's RATE (signal → value), not
                // its TYPE: a declared signature still says what the parameter
                // is. Binding a fresh untyped variable instead erased the
                // signature for the second attempt, which is how
                // `g :: Double -> Double -> Double; g x y = quot x y` slipped
                // past the `Integral Double` check — the first attempt reported
                // it and the retry, having forgotten `Double`, did not.
                let ty = match sig_param_tys.as_ref().and_then(|tys| tys.get(i).cloned()) {
                    Some(t) => t,
                    None => {
                        let v = ctx.next.get();
                        ctx.next.set(v + 1);
                        ValueTy::Var(v)
                    }
                };
                ctx.locals
                    .insert(p.name.clone(), ArrowTy::value_channel(ty));
            }
            // Complete-mode recursion: the value-track retry re-registers the
            // CURRENT decl's placeholder scheme with VALUE-rate channels, so a
            // self-recursive reference (`countdown (n - 1)` inside `countdown`)
            // resolves to the value track. Recursion in the lazy model IS the
            // value track; the placeholder's signal default would otherwise
            // leak into the recursive call and fail any value-demanding site.
            if ctx.mode == Mode::Complete {
                // Re-register the CURRENT decl as value-rate (self-recursion).
                rerate_value(ctx, decl.name(), params.len(), leading_lambda_count(&body));
                // Also re-register the top-level decls this body REFERENCES —
                // mutual recursion (`even` calls `odd`) would otherwise leave
                // the partner on a signal placeholder and fail value-demanding
                // sites inside this body.
                let mut refs = HashSet::new();
                collect_ref_names(&body, &mut refs);
                for n in refs {
                    if let Some(s) = ctx.decls.get(n.as_str()) {
                        let lam_count = s.lam_count;
                        let body_lams = s.body.as_ref().map(leading_lambda_count).unwrap_or(0);
                        rerate_value(ctx, n.as_str(), lam_count, body_lams);
                    }
                }
            }
            let retry = infer_expr_expected(ctx, &body, sig_ret.clone());
            // Carry the VALUE-track retry's resolved λ-parameter types in the
            // returned body type: the body's value demands (`tail xs` → xs :
            // List, `k - 1.0` → k : Double) resolve the fresh param vars here,
            // and the final scheme would otherwise discard them (λ-params are
            // stored as signal scalars). `decl_scheme` lifts them into the
            // scheme, and lowering derives `fn_param_tys` from there — no
            // separate side-channel is needed.
            let lambda_param_tys = if retry.is_ok() {
                let mut param_tys = Vec::with_capacity(params.len());
                for p in &params {
                    let lt = ctx.locals.get(p.name.as_str()).cloned();
                    let vty = match lt {
                        Some(t) => t.vty.clone(),
                        _ => ValueTy::double_ty(&ctx.env),
                    };
                    let resolved = ctx.subst.resolve_value(&vty);
                    // An unresolvable parameter (a Var never constrained by the
                    // body — a recursive call's arguments are not re-inferred)
                    // is a v1 scalar λ-parameter: Double.
                    param_tys.push(match resolved {
                        ValueTy::Var(_) => ValueTy::double_ty(&ctx.env),
                        other => other,
                    });
                }
                param_tys
            } else {
                Vec::new()
            };
            (retry, lambda_param_tys)
        }
    };
    // The body's OWN context, captured while it is still installed: its class
    // variables are ASSUMED here, so their residual demands must not leave the
    // body — nothing outside it can supply the dictionary. Every OTHER demand is
    // a real obligation of this definition and travels to the enclosing group.
    let given_ids: Vec<TypeVarId> = ctx.given.iter().filter_map(|g| g.id).collect();
    // Judge each demand against THIS declaration's context WHILE it is
    // installed: the filter below used to drop every demand on a given variable
    // without asking which class the given supplied, so the demand vanished and
    // stage 3 defaulted the variable to `Double` — binding the caller's
    // variable inside the body. Measured on GHC 9.10.3: `x :: a; x = 1.0` →
    // `No instance for 'Fractional a'`; `q :: Num a => a; q = 5` → accepted
    // (a given `Num` witnesses the integer literal); `i :: Num a => a; i =
    // 42.0` → `Could not deduce 'Fractional a'`.
    //
    // `entails` walks the superclass tower, so `Fractional a` supplies `Num a`
    // (`typeclass Num a => Fractional a`) and `h :: Fractional a => a; h = 5`
    // stays accepted.
    let mut unsupplied: Option<(String, Span)> = None;
    let mut carried: Vec<Residual> = Vec::new();
    if let Some(saved) = saved_residual {
        let body_residual: Vec<Residual> = std::mem::replace(&mut ctx.residual, saved);
        for r in body_residual {
            if given_ids.contains(&r.var) {
                let witnessed = ctx.given.iter().any(|g| {
                    g.id == Some(r.var) && ctx.env.entails(&g.class, &r.class, ctx.module)
                });
                if !witnessed && unsupplied.is_none() {
                    unsupplied = Some((r.class.clone(), r.span));
                }
            }
            // Every demand still travels out: the module boundary discharges
            // the ones the group's context supplies and reports the rest.
            carried.push(r);
        }
    }
    ctx.locals = saved_locals;
    ctx.given = saved_given;
    ctx.subst.rigid_name = saved_rigid;
    ctx.in_signed_body = saved_signed;
    if let Some((class, span)) = unsupplied {
        return Err(CompileError::Type {
            msg: format!(
                "the body needs `{class}` at the signature's type variable, but the declared \
                 context does not supply it"
            ),
            span,
        });
    }
    ctx.residual.extend(carried);
    result.map(|ty| DefBodyTy {
        ty,
        sig_params: sig_param_tys.cloned().unwrap_or_default(),
        sig_ret: sig_conversion.as_ref().map(|(_, ret, _)| ret.clone()),
        sig_vars: sig_conversion
            .as_ref()
            .map(|(_, _, vars)| vars.clone())
            .unwrap_or_default(),
        lambda_param_tys,
    })
}

/// Type a class-constrained definition's body ONCE, under its GIVEN constraints
/// (design §3.0).
///
/// `mk p v :: Ix i => Tuple2 i i -> Double -> Double` is the judgement
/// `Ix i => Tuple2 i i -> Double -> Double`: the class variable `i` is ASSUMED, not
/// solved. The body is therefore typed with `Ix i` in scope, so `rangeSize p`
/// resolves against the incoming `Ix` DICTIONARY (an abstract witness) instead
/// of demanding a concrete index type — which is exactly the old bug this
/// replaces (typing `p` as the scalar `Double` default and failing).
///
/// The body's result is then checked against the signature's declared result
/// type, so an ill-typed constrained body (`mk p :: Ix i => Tuple2 i i -> Double =
/// "nope"`) is rejected at LOAD rather than per call site.
///
/// GIVEN constraints are visible to nested λ-bodies and `where` definitions too
/// (`ctx.given` is saved and restored around the body, and λ bodies clear the
/// Re-register a decl's placeholder scheme with VALUE-rate channels (complete
/// mode): recursion in the lazy model IS the value track, and a signal-default
/// placeholder would leak into a recursive call and fail any value-demanding
/// site. `lam_count` is the number of λ-parameters.
fn rerate_value(ctx: &mut Ctx, name: &str, lam_count: usize, body_lams: usize) {
    // A definition with a DECLARED signature already has value-rate channels:
    // its scheme came from that signature, not from a recursion placeholder, so
    // re-registering it with a fresh unconstrained one DISCARDS the declared
    // types. Measured: `x :: Int; x = 1; x + 2.0` then typechecked in `Complete`
    // and was rejected in `Strict` — the evaluation mode decided typing (OD-65).
    //
    // The placeholder is recognisable by SHAPE: every parameter and the result
    // are BARE variables. A declared signature always puts something else
    // somewhere — `numerator :: Ratio a -> a` is `Thunk([Con(Ratio,[Var])],[Var])`.
    let is_placeholder = ctx.decls.get(name).is_some_and(|s| {
        let bare = |t: &ValueTy| matches!(t, ValueTy::Var(_));
        match &s.ty.vty {
            ValueTy::Var(_) => true,
            ValueTy::Thunk(arg, ret) => bare(arg) && bare(ret),
            _ => false,
        }
    });
    if !is_placeholder {
        return;
    }
    let mut ins = Vec::with_capacity(lam_count);
    for _ in 0..lam_count {
        let v = ctx.next.get();
        ctx.next.set(v + 1);
        ins.push(ValueTy::Var(v));
    }
    let out = ctx.next.get();
    ctx.next.set(out + 1);
    let vty = if lam_count == 0 && body_lams == 0 {
        ValueTy::Var(out)
    } else if lam_count == 0 {
        let mut ty = ValueTy::Var(out);
        for _ in 0..body_lams {
            let v = ctx.next.get();
            ctx.next.set(v + 1);
            ty = ValueTy::thunk(ValueTy::Var(v), ty);
        }
        ty
    } else {
        nest_thunk(&ins, ValueTy::Var(out))
    };
    ctx.decls.insert(
        name.to_string(),
        Scheme {
            lam_count,
            // A placeholder is not a source binding spelling, so it never
            // claims a written parameter list.
            wrote_params: false,
            vars: vec![],
            // A recursion placeholder is a fresh unconstrained signature, so it
            // carries no class context.
            constraints: Vec::new(),
            ty: ArrowTy { vty },
            body: None,
        },
    );
}

/// Collect every user-definition name referenced by `e` (a `Ref` or an applied
/// Split a definition list into §4.5.1 DECLARATION GROUPS, in dependency order.
///
/// Report §4.5.1: "A binding `b1` depends on a binding `b2` in the same list of
/// declarations if either `b1` contains a free identifier that has no type
/// signature and is bound by `b2`, or `b1` depends on a binding that depends on
/// `b2`. A declaration group is a minimal set of MUTUALLY DEPENDENT bindings.
/// Hindley-Milner type inference is applied to each declaration group in
/// dependency order."
///
/// Measured on GHC 9.10.3, one module, `foo = 1; bar = 2`:
///
/// * `main = foo + 1.5` → `foo :: Double`, `bar :: Integer` — independent
///   bindings are SEPARATE groups, so only the reached one is constrained.
/// * `bar = 2; foo = bar + 1; main = foo + 1.5` → both `Double` — one group,
///   because `foo` depends on `bar`.
///
/// So the unit is a minimal dependency cluster, NOT the module and not a single
/// function: the module is too coarse (it would tie `bar` to `foo`) and one
/// binding is too fine (a mutual pair would lose its shared variable).
///
/// Module boundaries DO stop a dependency: a `foo = 1` compiled in module A is
/// `Integer` no matter how module C applies it.
fn declaration_groups(decls: &[Decl]) -> Vec<Vec<usize>> {
    let n = decls.len();
    let mut index_of: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (i, d) in decls.iter().enumerate() {
        if !d.is_type_declaration() {
            index_of.insert(d.name(), i);
        }
    }
    let mut edges: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    for (i, decl) in decls.iter().enumerate() {
        // AN INSTANCE'S BODIES ARE ITS METHODS' BODIES — one per METHOD.
        //
        // `Decl::body()` answers a single `&Expr`; an instance has none, because
        // a method is a definition in its own right (§4.3.1: the INSTANCE gives
        // equations, the CLASS gives the signature). `desugar` has already
        // merged each method's clauses into ONE body (§4.4.3: `m [] = …; m (x:xs)
        // = …` is one function), so `method_bodies` has one entry per method —
        // not one per clause, and there is no ambiguity about which text a
        // reference comes from.
        //
        // Those bodies ARE definitions of this module and can name other
        // declarations, so their references decide the group order. Without
        // them, `instance S Double where { s x = double_it x }` was ordered
        // ahead of `double_it y = y + y`, and the method body reported
        // `unknown identifier double_it`.
        let mut refs = HashSet::new();
        if let Decl::Instance { method_bodies, .. } = decl {
            for (_, body) in method_bodies {
                collect_ref_names(body, &mut refs);
            }
        }
        if decl.is_type_declaration() {
            if refs.is_empty() {
                continue;
            }
        } else {
            collect_ref_names(decl.body(), &mut refs);
        }
        for r in refs {
            if let Some(&j) = index_of.get(r.as_str()) {
                if j != i {
                    edges[i].insert(j);
                }
            }
        }
    }
    // Strongly connected components (iterative Tarjan: one frame per definition
    // would be a stack hazard on a large module). Tarjan finishes a component
    // only after every component it REACHES, and an edge goes definition ->
    // DEPENDENCY, so components come out with dependencies first — the order
    // inference must use.
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut comp = vec![usize::MAX; n];
    let mut next_index = 0usize;
    let mut next_comp = 0usize;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;
        let mut work: Vec<(usize, Vec<usize>)> =
            vec![(root, edges[root].iter().copied().collect())];
        while let Some((v, succ)) = work.last_mut() {
            let v = *v;
            if let Some(w) = succ.pop() {
                if index[w] == usize::MAX {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    work.push((w, edges[w].iter().copied().collect()));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                work.pop();
                if let Some((parent, _)) = work.last() {
                    let p = *parent;
                    low[p] = low[p].min(low[v]);
                }
                if low[v] == index[v] {
                    loop {
                        let w = stack.pop().expect("a component is non-empty");
                        on_stack[w] = false;
                        comp[w] = next_comp;
                        if w == v {
                            break;
                        }
                    }
                    next_comp += 1;
                }
            }
        }
    }
    let mut comps: Vec<Vec<usize>> = vec![Vec::new(); next_comp];
    for i in 0..n {
        comps[comp[i]].push(i);
    }
    comps.retain(|g| !g.is_empty());
    comps
}

/// callee) into `out`.
fn collect_ref_names(e: &Expr, out: &mut HashSet<String>) {
    collect_ref_names_scoped(e, &HashSet::new(), out)
}

/// Free names of `e` in binding order: a λ parameter, a `let` binding, or a
/// match arm's pattern variables SHADOW a top-level definition of the same
/// name. Without this, `(a, b) = (1.0, 2.0); probe = a + b` produced a bogus
/// cycle (the pattern-bound `a`/`b` looked like references to the top-level
/// `a`/`b`), which merged the three into one binding group and defaulted
/// `a + b` at `Integer` before the pattern bindings were generalised.
fn collect_ref_names_scoped(e: &Expr, bound: &HashSet<String>, out: &mut HashSet<String>) {
    match e {
        Expr::Ref(name, _, _) => {
            if !bound.contains(name) {
                out.insert(name.to_string());
            }
        }
        Expr::Apply { callee, arg, .. } => {
            collect_ref_names_scoped(callee, bound, out);
            collect_ref_names_scoped(arg, bound, out);
        }
        Expr::Neg(inner, _) => collect_ref_names_scoped(inner, bound, out),
        Expr::Lambda { param, body, .. } => {
            let mut inner = bound.clone();
            inner.insert(param.name.clone());
            collect_ref_names_scoped(body, &inner, out);
        }
        Expr::Let { decls, body, .. } => {
            let mut inner = bound.clone();
            for d in decls {
                if !d.is_type_declaration() {
                    inner.insert(d.name().to_string());
                }
            }
            for d in decls {
                if !d.is_type_declaration() {
                    collect_ref_names_scoped(d.body(), &inner, out);
                }
            }
            collect_ref_names_scoped(body, &inner, out);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_ref_names_scoped(scrutinee, bound, out);
            for arm in arms {
                let mut inner = bound.clone();
                pattern_bound_names(&arm.pattern, &mut inner);
                for (gs, body) in &arm.guards {
                    let mut gbound = inner.clone();
                    for g in gs {
                        match g {
                            crate::ast::Guard::Bool(e) | crate::ast::Guard::Pat(_, e) => {
                                collect_ref_names_scoped(e, &gbound, out);
                            }
                            crate::ast::Guard::Let(ds) => {
                                for d in ds {
                                    if !d.is_type_declaration() {
                                        gbound.insert(d.name().to_string());
                                    }
                                }
                                for d in ds {
                                    if !d.is_type_declaration() {
                                        collect_ref_names_scoped(d.body(), &gbound, out);
                                    }
                                }
                            }
                        }
                        if let crate::ast::Guard::Pat(p, _) = g {
                            pattern_bound_names(p, &mut gbound);
                        }
                    }
                    collect_ref_names_scoped(body, &gbound, out);
                }
            }
        }
        Expr::Ctor { fields, .. } => {
            for (_, v) in fields {
                collect_ref_names_scoped(v, bound, out);
            }
        }
        Expr::FieldProject { record, .. } => collect_ref_names_scoped(record, bound, out),
        Expr::FieldUpdate { record, value, .. } => {
            collect_ref_names_scoped(record, bound, out);
            collect_ref_names_scoped(value, bound, out);
        }
        Expr::Annot { expr, .. } => collect_ref_names_scoped(expr, bound, out),
        Expr::Do { stmts, result, .. } => {
            let mut inner = bound.clone();
            for st in stmts {
                match st {
                    crate::ast::DoStmt::Bind(pat, e) => {
                        collect_ref_names_scoped(e, &inner, out);
                        pattern_bound_names(pat, &mut inner);
                    }
                    crate::ast::DoStmt::Stmt(e) => collect_ref_names_scoped(e, &inner, out),
                    crate::ast::DoStmt::Let(ds) => {
                        for d in ds {
                            if !d.is_type_declaration() {
                                inner.insert(d.name().to_string());
                            }
                        }
                        for d in ds {
                            if !d.is_type_declaration() {
                                collect_ref_names_scoped(d.body(), &inner, out);
                            }
                        }
                    }
                }
            }
            collect_ref_names_scoped(result, &inner, out);
        }
        _ => {}
    }
}

/// Insert every variable a pattern binds into `bound`.
fn pattern_bound_names(p: &Pattern, bound: &mut HashSet<String>) {
    match p {
        Pattern::Var(n) => {
            bound.insert(n.clone());
        }
        Pattern::Ctor(_, _, args) => {
            for a in args {
                pattern_bound_names(a, bound);
            }
        }
        Pattern::Record(_, _, fields) => {
            for (_, a) in fields {
                pattern_bound_names(a, bound);
            }
        }
        Pattern::As(n, inner) => {
            bound.insert(n.clone());
            pattern_bound_names(inner, bound);
        }
        Pattern::Irrefutable(inner) | Pattern::Bang(inner) => pattern_bound_names(inner, bound),
        Pattern::UnboxedTuple1(a) => pattern_bound_names(a, bound),
        Pattern::UnboxedTuple2(a, b) => {
            pattern_bound_names(a, bound);
            pattern_bound_names(b, bound);
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            pattern_bound_names(a, bound);
            pattern_bound_names(b, bound);
            pattern_bound_names(c, bound);
        }
        _ => {}
    }
}

/// Infer a group of mutually-recursive definitions (top-level, where, or let).
/// Two-phase: first register placeholder schemes for all names, then infer
/// each body with the full mutual environment.
/// Type ONE module's declarations into `ctx`.
///
/// The module boundary is the natural place to close a binding group: a module's
/// definitions are mutually recursive within themselves and see every earlier
/// module's schemes (seeded into `ctx.decls` by [`Ctx::for_module`]).
pub(crate) fn infer_module_into(ctx: &mut Ctx, decls: &[Decl]) -> Result<(), CompileError> {
    for group in declaration_groups(decls) {
        let group_decls: Vec<Decl> = group.iter().map(|&i| decls[i].clone()).collect();
        infer_decl_group(ctx, &group_decls)?;
        // A DEMAND IS RESOLVED WHILE ITS FRAME IS ALIVE.
        //
        // The group's variables are solved exactly here — unification filled
        // them while the group was typed, and §4.3.4's defaulting runs at the
        // close. Waiting for the whole module meant a demand stayed a variable
        // through every LATER group's typing, and a compiler module's body typed
        // in between contributed its own abstract demands to the same list
        // (measured: 64 of them displaced the program's four). A demand that
        // outlives its frame names nothing, so this is its natural scope.
        resolve_deferred_demands(ctx);
    }
    let top_names: HashSet<String> = decls
        .iter()
        .filter(|d| !d.is_type_declaration())
        .map(|d| d.name().to_string())
        .collect();
    let deferred = std::mem::take(&mut ctx.deferred_defaults);
    ctx.residual.extend(deferred);
    discharge_residuals(ctx)?;
    if ctx.default_allowed {
        default_residuals(ctx, &top_names, None)?;
    }
    discharge_residuals(ctx)?;
    refresh_group_schemes(ctx, decls);
    // The same re-resolution for the SPAN-keyed type record. `value_tys` is
    // written while the expression is being inferred, so an entry taken before
    // a variable was solved still holds the VARIABLE
    // (`Thunk(Tuple2 Var(28) Var(29), …)`). Every other consumer of that record
    // is a reader of the FINISHED answer, so the record is re-resolved here —
    // the one place that already knows the group is complete.
    refresh_value_tys(ctx);
    Ok(())
}

/// Re-resolve every span→type entry through the final substitution.
///
/// `value_tys` is the single channel from inference to lowering for "the type
/// of the expression at this SPAN". It is filled DURING inference (see
/// `infer_expr_expected`), so an entry recorded before a variable was solved
/// keeps the variable. Measured on `ixmap`'s second argument:
///
/// ```text
///   value_tys[(33,53)] = Thunk(Tuple2 Var(28) Var(29), Tuple2 Var(29) Var(28))
/// ```
///
/// The lambda was typed before `j` was solved by the THIRD argument (`Array j
/// e`); after the group closes the same span means
/// `Thunk(Tuple2 (Tuple2 Integer Integer) …, Tuple2 …)`. Lowering reads only the
/// finished answer, so it reads this.
fn refresh_value_tys(ctx: &mut Ctx) {
    let subst = ctx.subst.clone();
    let keys: Vec<(usize, usize)> = ctx.value_tys.keys().copied().collect();
    for k in keys {
        if let Some(v) = ctx.value_tys.get(&k).cloned() {
            let resolved = subst.resolve_value(&v);
            // A SPAN WHOSE TYPE STILL MENTIONS A VARIABLE HAS NO ANSWER.
            //
            // The record is the ONE channel from inference to lowering for "the
            // type of the expression at this span", so an entry is a claim. A
            // claim containing a variable is not one: nothing outside this pass
            // can solve it, and a consumer that reads it substitutes its own
            // guess — measured, the old `Double` fallback then turned `rangeSize b`
            // (recorded `Tuple2 Var(310) Var(310)` from the body of `listArray`,
            // typed with an ABSTRACT head) into `Ix Double`.
            //
            // Dropping it is the honest answer and the ACTIVE one: lowering
            // then asks the body to type itself at the real call site, where the
            // variable IS solved (`dispatch_from_body_typing`). A stale
            // variable is worse than an absent entry.
            ctx.value_tys.insert(k, resolved);
        }
    }
    // The `runSTArray` payload needs no separate record: it IS the type of the
    // `runSTArray` application, which `value_tys` already holds at that span and
    // which the loop above has just re-resolved. A second map carried the same
    // answer and had to be re-resolved in step — measured identical at every
    // `runST`/`runSTArray` span in three programs.
}

fn infer_decl_group(ctx: &mut Ctx, decls: &[Decl]) -> Result<(), CompileError> {
    infer_decl_group_scoped(ctx, decls, false)
}

/// Infer a group of definitions, saying whether the group is NESTED inside
/// another definition.
///
/// A nested group (`let`/`where`) captures the enclosing λ-parameters, so its
/// bodies are inferred with the enclosing `ctx.locals` still in scope (Haskell
/// 2010 §4.4.3.3: a `where` clause sees the declaration's formal parameters).
/// A top-level group starts from an empty local scope.
fn infer_decl_group_scoped(
    ctx: &mut Ctx,
    decls: &[Decl],
    nested: bool,
) -> Result<(), CompileError> {
    infer_decl_group_scoped_at(ctx, decls, nested, None)
}

/// [`infer_decl_group_scoped`] carrying the ENCLOSING position's expectation,
/// so a `let` binding is not defaulted while that position can still solve it
/// (Haskell 2010 §4.4.1.2, OD-56).
fn infer_decl_group_scoped_at(
    ctx: &mut Ctx,
    decls: &[Decl],
    nested: bool,
    deferred_position: Option<&ValueTy>,
) -> Result<(), CompileError> {
    if decls.is_empty() {
        return Ok(());
    }
    // A NESTED group IS a scope: its bindings shadow the enclosing ones and must
    // not outlive it (Haskell 2010 §3.17). The stack is the only place that fact
    // lives — there is no `saved_*` pair here to forget, and no depth counter to
    // consult: `pop_scope` restores the enclosing tables wholesale.
    if nested {
        ctx.push_scope();
    }
    let result = infer_decl_group_inner(ctx, decls, deferred_position);
    // INSTANCE BODIES ARE A MODULE-LEVEL THING.
    //
    // `Decl::Instance` is a `topdecl` (Haskell 2010 §4.3.1): a `let`/`where`
    // group holds value bindings only, so the registry keyed by this module has
    // the same instances at every nesting level. Running the walk for a NESTED
    // group re-entered every instance body of the module once per `let` — and a
    // body that performs an action (`hold x = runST (let act = … in act)`)
    // entered itself again from inside, forever (measured: compiler stack
    // overflow, 3010 entries deep, in `runst_forces_a_thunk_argument`).
    let result = result;
    if nested {
        ctx.pop_scope();
    }
    result
}

fn infer_decl_group_inner(
    ctx: &mut Ctx,
    decls: &[Decl],
    deferred_position: Option<&ValueTy>,
) -> Result<(), CompileError> {
    // Phase 1: placeholder schemes for all names
    for decl in decls {
        // AN INSTANCE BINDS NO NAME, so it has no placeholder scheme. Its
        // METHODS are typed in Phase 2 under the CLASS's signatures (§4.3.1);
        // there is nothing to reserve here.
        if decl.is_type_declaration() || matches!(decl, Decl::Instance { .. }) {
            continue;
        }
        // A name the PRELUDE (or any imported module) already provides is not a
        // duplicate: both bindings exist and the USE is what reports the
        // ambiguity. Only two declarations in THIS module collide here.
        //
        // A NESTED group (`let`/`where`) shadows the enclosing scope instead of
        // colliding with it (Haskell 2010 §3.17): `let p = … in …` inside a body
        // whose own group already has a `p` is legal, and the inner `p` simply
        // wins for the rest of the block. Without this, a Prelude method body
        // that binds `let p = …` could not be inlined into a module that also
        // declares `p` — measured: `p = 1.0;` alone failed with `duplicate
        // definition \`p\`` because `Monad IO`'s `(>>=)` body binds `let p = …`.
        // GHC 9.10.3 accepts it; the two `p`s are in different scopes.
        // Two declarations collide only when both are in THIS group. A name the
        // ENCLOSING scope has is a legal shadow (Haskell 2010 §3.17), so it is
        // recorded as such and restored when the group ends.
        let name = decl.name().to_string();
        let declared_here = match ctx.scopes.last_mut() {
            Some(scope) => {
                let already = scope.declared.iter().any(|(n, _)| *n == name);
                if !already {
                    // Remember what this name was OUTSIDE the group: a scheme it
                    // shadows (restored on exit), or `None` (removed on exit).
                    let outer = ctx.decls.get(&name).cloned();
                    scope.declared.push((name.clone(), outer));
                }
                already
            }
            // No open scope: this is a MODULE-level group, where the module's own
            // earlier declaration is the collision.
            None => ctx.decls.contains_key(&name) && !ctx.imported_names.contains(&name),
        };
        if declared_here {
            return Err(CompileError::Type {
                msg: format!("duplicate definition `{}`", decl.name()),
                span: decl.body().span(),
            });
        }
        // A DATA CONSTRUCTOR occupies its own space (§1.4 `conid`), so a
        // definition of the same spelling is not a SHADOW — it is a clash with
        // a constructor, and Haskell 2010 does not allow one.
        //
        // Measured on GHC 9.10.3: `data P = P` beside `P :: Int; P = 5` is
        // "Invalid data constructor `P` in type signature", and `data P = P`
        // beside `P = 1.0` is read as a PATTERN binding of the constructor and
        // rejected for its arity. Either way the name is taken.
        //
        // Before the spaces were split a constructor lived in the VALUE space,
        // so `ctx.decls` caught this by accident. With `Con` separate, the
        // question has to be asked of the constructor space explicitly.
        if ctx
            .env
            .declared_in(ctx.module, name.as_str(), crate::types::ty::NameSpace::Con)
            .is_some()
        {
            return Err(CompileError::Type {
                msg: format!(
                    "`{name}` is a data constructor, so it cannot also be defined as a value"
                ),
                span: decl.body().span(),
            });
        }
        // An explicit `::` signature is the call-site contract: remember the
        // name so the argument check treats its parameter types as the concrete
        // types the user wrote (see [`Ctx::sig_decls`]).
        // The placeholder's shape comes from the BODY: a definition binds a name
        // to an expression (Haskell 2010 §4.4.3.1), so its λ-count is how many
        // λs the body's head builds. A nest must already be a function value,
        // otherwise a recursive self-call in the body cannot dispatch — `take`
        // would see a bare placeholder var and report "expects 0 argument(s)".
        let body_lams = leading_lambda_count(decl.body());
        // AN ALIAS TAKES ITS TARGET'S SHAPE (OD-113).
        //
        // `let f = g in f x` binds `f` to a bare name. The λ-count of that body
        // is 0, so the placeholder made `f` a VALUE and the call site answered
        // "`f` expects 0 argument(s), got 1" — while `let f = \a -> a in f x`
        // (λ-count 1) and `let f = k in f x` (where `k` is a TOP-LEVEL function
        // whose real scheme is already visible) both worked.
        //
        // GHC 9.10.3 accepts all three: a binding's type is the type of its
        // body, and an alias body is the aliased name's type. A PARAMETER alias
        // is the case that had nothing to rescue it — the parameter's type is
        // still a variable, so no later pass could repair the 0.
        //
        // Only the headline SHAPE is copied (the arrow nest and its λ-count),
        // not the scheme itself: `g`'s own quantified variables belong to `g`,
        // and re-using its ids here would alias two bindings' variables.
        let alias_shape: Option<(usize, ValueTy)> = match decl.body() {
            Expr::Ref(target, _, _) => {
                let resolved = ctx
                    .locals
                    .get(target)
                    .map(|a| a.vty.clone())
                    .or_else(|| ctx.decls.get(target).map(|sc| sc.ty.vty.clone()));
                resolved.map(|shape| {
                    let n = thunk_depth(&shape);
                    (n, shape)
                })
            }
            _ => None,
        };
        let (lam_count, vty) = match alias_shape {
            Some((n, shape)) => (n, shape),
            None => {
                let out = ctx.fresh_vty();
                let mut v = out;
                for _ in 0..body_lams {
                    let arg = ctx.fresh_vty();
                    v = ValueTy::thunk(arg, v);
                }
                (body_lams, v)
            }
        };
        ctx.decls.insert(
            decl.name().to_string(),
            Scheme {
                lam_count,
                wrote_params: decl.wrote_params(),
                vars: vec![],
                // Placeholder scheme: the class context (if any) is recorded
                // when the real scheme replaces this one in phase 2.
                constraints: Vec::new(),
                ty: ArrowTy { vty },
                // The body travels WITH the binding: `func_target` follows a
                // first-class value through it, and a separate map could
                // disagree (and had to be saved/restored alongside).
                body: Some(decl.body().clone()),
            },
        );
    }

    // Phase 2: infer bodies with placeholder visibility
    for decl in decls {
        // An INSTANCE has no single body: it carries one equation set per
        // method, each typed under the CLASS's declared signature. Typed AFTER
        // the group (see below), because a method body calls the module's own
        // functions and those must already carry their REAL schemes.
        if matches!(decl, Decl::Instance { .. }) {
            continue;
        }
        if decl.is_type_declaration() {
            continue;
        }
        // A TOP-LEVEL binding may not have an UNLIFTED type. Measured on GHC
        // 9.10.3: `x = 42#` is "Top-level bindings for unlifted types aren't
        // allowed". This is NOT the levity-unification rule (`c (42# :: Int#)`
        // and `List Int#` above): a top-level binding is a CAF, and a CAF whose
        // value is unlifted would have to be a thunk of an unlifted value, which
        // has no representation. A LOCAL `let y = 42#` is fine in GHC and stays
        // fine here — the rule is about CAFs, not about the type.
        check_top_level_binding_levity(ctx, decl)?;
        // A `where` block scopes over the WHOLE equation (Haskell 2010
        // §4.4.3.3), so its bindings must be visible while the BODY is typed —
        // not only while the block itself is. Kept as a `let`-shaped scope here
        // for the CONSTRAINED form, whose `where_decls` survive desugaring
        // (`attach_where` folds them into the body for every other definition).
        let where_scope = !decl.where_decls().is_empty();
        if where_scope {
            ctx.push_scope();
            infer_decl_group_scoped(ctx, decl.where_decls(), false)?;
        }
        let body_ty = infer_decl_body(ctx, decl);
        if where_scope {
            ctx.pop_scope();
        }
        let body_ty = body_ty?;
        // M10 marker: a signature-less CURRIED definition (`at a i = a ! i`,
        // whose body is a λ-nest) recovers structured parameter types
        // (`Array i e`) from the constrained `(!)` inside the λ-body, but the
        // recovered shapes surface only at the call site. Remember the name so
        // a call-site mismatch can point at the missing annotation instead of
        // dumping the recovered shapes.
        if decl.sig().is_none() && leading_lambda_count(decl.body()) > 0 {
            ctx.retry_inferred_decls.insert(decl.name().to_string());
        }
        let lam_count = decl_scheme_arity(decl);
        let (vty, constraints) = decl_scheme(ctx, decl, &body_ty, lam_count)?;
        let resolved = ctx.subst.apply(&ArrowTy { vty });
        // A SIGNATURE-LESS top-level value whose INFERRED type is unlifted is
        // the same defect as the declared case above (GHC: `x = 42#` is "Top-
        // level bindings for unlifted types aren't allowed"). The inferred type
        // is only known here, so the check has its two halves at the two points
        // where each becomes known.
        // A FUNCTION whose RESULT is unlifted is fine (`f :: Int# -> Int#`), so
        // the test is the RESULT only when the scheme really has no arguments —
        // `decl.arity()` counts a WRITTEN parameter list, which is the
        // distinction `lam_count == 0` gets wrong for `f x = x` (its λ-nest is
        // in the body, not in a parameter list).
        let arity = decl.arity();
        let result_is_unlifted = match &resolved.vty {
            ValueTy::Thunk(_, ret) => {
                matches!(ctx.subst.resolve_value(ret), ValueTy::Prim(_))
            }
            other => matches!(other, ValueTy::Prim(_)),
        };
        let _ = lam_count;
        if decl.sig().is_none() && arity == 0 && lam_count == 0 && result_is_unlifted {
            return Err(CompileError::Type {
                msg: "a top-level binding cannot have an unlifted type: an unlifted                       value has no thunk representation"
                    .to_string(),
                span: decl.body().span(),
            });
        }
        let vars = free_vars_quantified(ctx, &resolved);
        ctx.decls.remove(decl.name());
        ctx.decls.insert(
            decl.name().to_string(),
            Scheme {
                lam_count,
                wrote_params: decl.wrote_params(),
                vars,
                constraints,
                ty: resolved,
                // The body was recorded by the placeholder; the finalized scheme
                // replaces the TYPE, not the binding's body.
                body: ctx.decls.get(decl.name()).and_then(|s| s.body.clone()),
            },
        );
    }

    // Second pass: re-infer with actual schemes for correct signal port counts.
    // This is the pass whose variables the finished program carries, so literal
    // typing is recorded only here.
    let saved_final = ctx.final_pass;
    let group_names: HashSet<String> = decls
        .iter()
        .filter(|d| !d.is_type_declaration())
        .map(|d| d.name().to_string())
        .collect();
    // The placeholder pass's residuals name ITS variables, which the finished
    // program does not carry; drop them so only the final pass's constraints are
    // discharged and defaulted.
    ctx.residual.clear();
    ctx.final_pass = true;
    // INSTANCE METHOD BODIES ARE TYPED AFTER THE GROUP.
    //
    // A method body calls the module's own functions (`length xs =
    // foldlOverList …`), so those must already carry their REAL schemes — the
    // placeholder pass would hand the body a bare variable and its literals
    // would stay `Num a`. Collecting them here and typing them below, in the
    // same FINAL pass, matches what GHC does: §4.5.5 fixes a binding group's
    // types together, and an instance's methods are part of the group.
    let mut instance_decls: Vec<&Decl> = Vec::new();
    for decl in decls {
        if matches!(decl, Decl::Instance { .. }) {
            instance_decls.push(decl);
            continue;
        }
        if decl.is_type_declaration() {
            continue;
        }
        // The FINAL pass types the body again, so it needs the same `where`
        // scope the first pass had. Without it the second pass typed `g x` with
        // the block already closed and reported `unknown identifier 'g'` —
        // measured on `f :: Integral a => a -> a; f x = g x where { g y = y; }`.
        let where_scope = !decl.where_decls().is_empty();
        if where_scope {
            ctx.push_scope();
            infer_decl_group_scoped(ctx, decl.where_decls(), false)?;
        }
        // The SELECTIONS this declaration's body made. A selection records the
        // dictionary a call site chose, and a choice made under a free variable
        // is not a solution — §4.5.5 must not quantify over it (see
        // `quantified_vars`).
        let sel_from = ctx.dict_selections.len();
        let body_ty = infer_decl_body(ctx, decl);
        if where_scope {
            ctx.pop_scope();
        }
        let body_ty = body_ty?;
        let sel_to = ctx.dict_selections.len().max(sel_from);
        let lam_count = decl_scheme_arity(decl);
        let (vty, constraints) = decl_scheme(ctx, decl, &body_ty, lam_count)?;
        let resolved = ctx.subst.apply(&ArrowTy { vty });
        let vars = quantified_vars(ctx, decl, &resolved, &ctx.dict_selections[sel_from..sel_to]);
        // A constraint is a DICTIONARY PARAMETER, so it needs a variable the
        // scheme actually carries. `decl_scheme` reads the residuals before
        // resolution, where a literal's target may still look free; by the time
        // the scheme is built that variable can have resolved to a concrete type
        // (`one = 1.0` → `Double`), leaving a constraint nothing could witness.
        // GHC 9.10.3 emits `D# 1.0##` for that CAF and builds no dictionary.
        let mut constraints: Vec<(String, TypeVarId)> = constraints
            .into_iter()
            .filter(|(_, v)| vars.contains(v))
            .collect();
        // A SIGNED declaration's scheme may only require classes its declared
        // CONTEXT supplies — a demand the context never offers is a dictionary
        // the caller could not hand over. Measured on GHC 9.10.3, where the
        // three cases differ exactly this way:
        //
        //   `x :: a;            x = 1.0` → `No instance for 'Fractional a'`
        //   `q :: Num a => a;   q = 5`   → accepted (Num witnesses the literal)
        //   `h :: Fractional a => a; h = 5` → accepted (Fractional entails Num)
        //
        // Without this the constraint was RECORDED and the scheme looked
        // identical to a legitimate `Fractional a => a`, so nothing later could
        // tell the two apart.
        if let Some(sig) = decl.sig() {
            let declared: Vec<String> = sig_constraints(sig)
                .iter()
                .map(|(c, _)| c.clone())
                .collect();
            if let Some((class, _)) = constraints
                .iter()
                .find(|(c, _)| !declared.iter().any(|d| ctx.env.entails(d, c, ctx.module)))
            {
                let class = class.clone();
                return Err(CompileError::Type {
                    msg: format!(
                        "the body needs `{class}` at the signature's type variable, but the \
                         declared context does not supply it"
                    ),
                    span: decl.body().span(),
                });
            }
            // Keep only what the context declares: the rest is what a CALLER
            // supplies, and that is the declared list, not this inferred one.
            constraints.retain(|(c, _)| declared.iter().any(|d| d == c));
            // A body that produces a CONCRETE type at a variable-bearing
            // signature has already committed the caller's variable, which the
            // context cannot undo: `i :: Num a => a; i = 42.0` made `a` a
            // `Double` through the literal's `Fractional` demand (dropped by the
            // retain above), yet the scheme still claims `Num a => a`. GHC
            // rejects it with `Could not deduce 'Fractional a'`; `i = True` is
            // `Couldn't match 'a' with 'Bool'`. Both reach here the same way, so
            // the test is the RESOLVED body type against the declared one.
            if let Some(declared_ret) = body_ty.sig_ret.as_ref() {
                if matches!(declared_ret, ValueTy::Var(_) | ValueTy::TyConVar(_))
                    && !matches!(
                        resolved.vty,
                        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::Thunk(..)
                    )
                {
                    return Err(CompileError::Type {
                        msg: format!(
                            "body of `{}` has type `{}`, but its signature declares `{}`: the \
                             declared variable is the caller's to choose",
                            decl.name(),
                            ctx.env.type_spelling(&resolved.vty),
                            ctx.env.type_spelling(declared_ret)
                        ),
                        span: decl.body().span(),
                    });
                }
            }
        }
        ctx.decls.remove(decl.name());
        ctx.decls.insert(
            decl.name().to_string(),
            Scheme {
                lam_count,
                wrote_params: decl.wrote_params(),
                vars,
                constraints,
                ty: resolved,
                // The body was recorded by the placeholder; the finalized scheme
                // replaces the TYPE, not the binding's body.
                body: ctx.decls.get(decl.name()).and_then(|s| s.body.clone()),
            },
        );
    }

    // An instance's METHODS are typed under the class's signatures, as ordinary
    // declarations (§4.3.1). A body that does not fit is a compile error, and a
    // literal inside one takes the signature's type — `length`'s `0`/`1` are
    // `Int` because §9.1 says the result is `Int`, not because a default chose.
    //
    // The `Scheme`s the walk writes are the method NAMES, which the instance
    // declares nowhere: they belong to the class, not to this module's value
    // table, so the table is saved and restored around the walk.
    if !instance_decls.is_empty() {
        let saved_decls = ctx.decls.clone();
        for decl in instance_decls {
            infer_instance_methods_of(ctx, decl)?;
        }
        ctx.decls = saved_decls;
    }

    // ---- Stage 2 and stage 3, at this binding group's close ----------------
    //
    // Everything above is stage 1: unification wrote the equations. What is left
    // in `ctx.residual` is the set of class constraints those equations did NOT
    // settle, and this is the one place that spends them — in the two separated
    // steps Haskell's inference has:
    //
    // * stage 2 ([`discharge_residuals`]) — a variable unification has since
    //   made CONCRETE must have an instance, and a missing one is
    //   `no instance of \`C\` for type \`T\``;
    // * stage 3 ([`default_residuals`]) — a variable still unresolved and not
    //   fixed by the group's own types takes `default (Integer, Double)`.
    ctx.final_pass = saved_final;
    discharge_residuals(ctx)?;
    // Stage 3 defaults the variables stage 2 could not spend, and hands back
    // the constraints whose variable had already become a STRUCTURE. Those are
    // stage 2's business again — a structure is not ambiguous, and its
    // instance must exist. Re-running stage 2 here is what rejects a mixed-type
    // list literal: `[1.0, [1.0]]` solves the first literal's `a` to `List b`,
    // stage 3 defaults the inner `b` to `Integer`, and `Num (List Integer)` has
    // no instance. Discharging after defaulting (not only before it) is the
    // order the two stages are separated to make possible.
    // Report §4.5.5 Rule 2: defaulting happens "when type inference for an
    // entire module is complete", NOT when a group closes. With one
    // module-wide group the two were the same thing; with §4.5.1's dependency
    // groups they are not, and defaulting early commits a variable a LATER
    // group could still settle (`bare = 1` then `bare + 1.5` must be `Double`).
    //
    // A NESTED group (`let`/`where`) still settles in place: its variables are
    // only visible inside it, and leaving them open would leak a variable into
    // the enclosing group's schemes.
    if ctx.nested_group_depth == 0 {
        // A residual whose variable this group GENERALISED is not ambiguous:
        // Report §4.3.4 calls a variable ambiguous when it is FREE in the type,
        // and a universally quantified one is not free. Such a residual belongs
        // to a body the group's SIGNATURE governs, so defaulting it would pin a
        // type the signature never had.
        //
        // Measured: `h :: Num b => b; h = 1` left a `Num` residual on `b`,
        // stage 3 defaulted it to `Integer`, and lowering then rejected the
        // `Double` use with "body of `h` has type `Integer`, but its signature
        // declares `Double`" — while GHC keeps `h :: forall b. Num b => b` and
        // accepts BOTH projections.
        let quantified: HashSet<TypeVarId> = ctx
            .decls
            .iter()
            .filter(|(n, _)| group_names.contains(n.as_str()))
            .flat_map(|(_, sc)| sc.vars.iter().copied())
            .collect();
        let open: Vec<Residual> = std::mem::take(&mut ctx.residual);
        let ambiguous: Vec<Residual> = open
            .into_iter()
            .filter(|r| {
                !matches!(
                    ctx.subst.resolve_value(&ValueTy::Var(r.var)),
                    ValueTy::Var(v) if quantified.contains(&v)
                )
            })
            .collect();
        ctx.deferred_defaults.extend(ambiguous);
    } else if ctx.default_allowed {
        default_residuals(ctx, &group_names, deferred_position)?;
    }
    discharge_residuals(ctx)?;
    // Stage 3 solved variables the schemes above were built from, so re-resolve
    // them: a scheme that kept a pre-defaulting variable would leave `1 + 2`'s
    // type a `Var` in `decl_schemes`, which is what call sites and lowering read.
    refresh_group_schemes(ctx, decls);
    // INSTANCE METHOD BODIES ARE TYPED HERE, UNDER THEIR CLASS'S SIGNATURE.
    //
    // A method body is an ordinary definition whose SIGNATURE the CLASS
    // declares (Haskell 2010 §4.3.1: `m :: a -> Int` in `class C a`), and the
    // instance supplies only the equations. Without typing it here the body had
    // no inferred type at all: `m t = 0` left the literal on `Num a` and stage 3
    // DEFAULTED it to `Integer`, while the class says the result is `Int`.
    // MEASURED: `length xs = foldlOverList (\n -> \_ -> n + 1) 0 xs` typed its
    // `0` as `Integer`, so `length` returned `Integer` where §9.1 says `Int`,
    // and 92 tests that read an `Int` result saw a different constructor.
    //
    // It is also the ONE place a method body's type is CHECKED: `m t = 1.0` in
    // an `m :: a -> Int` instance is an ordinary unification failure, and GHC
    // reports it as one. The separate `validate_instances` walk reached the same
    // judgement but threw its result away (`std::mem::take` of the records), so
    // nothing lowering reads ever saw it.
    //
    // The declarations are typed into THIS context so their spans land in this
    // module's `value_tys` — that map is what lowering asks "what type is this
    // position" (see `infer_method_value_vty_expected`).

    // The span-keyed type record gets the same re-resolution (see
    // `refresh_value_tys`): a `let`/`where` group settles in place, so its
    // entries must be re-resolved here too.
    refresh_value_tys(ctx);

    Ok(())
}

/// Type ONE instance's method bodies under the CLASS's declared signatures.
///
/// Haskell 2010 §4.3.1 puts the signature in the CLASS (`m :: a -> Int`) and
/// leaves the INSTANCE with equations only, so the class's signature — with the
/// class variable SUBSTITUTED by the instance's head — is the contract every
/// body must satisfy. That is precisely the shape of an ordinary declaration:
/// a name, a body, and an `::` ascription. So the body is typed by
/// CONSTRUCTING one and handing it to the same function that types any other
/// definition, [`infer_decl_body`].
///
/// Why the construction and not a second typing path: [`infer_decl_body`]'s
/// answer is an ASCRIPTION, not a hint. It types the body, then UNIFIES the
/// result with the declared type (§4.4.1.2) under RIGID signature variables.
/// That unification is what carries `Int` into a literal — by the time
/// `\n _ -> n + 1` has been typed, `n` is the signature's `Int`, so `1` is an
/// `Int`. Passing the result type IN as a hint instead (what this function used
/// to do) leaves the body's own `Num a` untouched: MEASURED, `length`'s `0` and
/// `1` stayed on `Num a`, stage 3 defaulted them to `Integer`, and `length`
/// returned `Integer` where §9.1 says `Int`.
///
/// A body whose type does not fit is a COMPILE ERROR — the unification GHC
/// performs (`instance C T where { m t = 1.0 }` for `m :: a -> Int` is
/// `No instance for Fractional Int`), not a lint.
///
/// A CONSTRAINTED instance (`instance (Monad m) => Arrow (Kleisli m)`) is
/// skipped: its head arguments are abstract until a call site binds them, and
/// its needs are re-derived where it is used — the same reason lowering skips
/// them when it picks a dictionary.
fn infer_instance_methods_of(ctx: &mut Ctx, decl: &Decl) -> Result<(), CompileError> {
    let Decl::Instance {
        class,
        head,
        method_bodies,
        module,
        ..
    } = decl
    else {
        return Ok(());
    };
    let Some(class_info) = ctx.class_of(class).cloned() else {
        return Ok(());
    };
    let Some(info) = ctx
        .env
        .instance_of(class.as_str(), &head_name_of(head), ctx.module)
        .cloned()
    else {
        return Ok(());
    };
    if !info.constraints.is_empty() {
        return Ok(());
    }
    // SORTED: `method_bodies` order must not decide which defect a run reports.
    let mut names: Vec<String> = method_bodies.iter().map(|(m, _)| m.clone()).collect();
    names.sort();
    for mname in names {
        let Some((_, body)) = method_bodies.iter().find(|(m, _)| *m == mname) else {
            continue;
        };
        let Some((_, sig)) = class_info
            .methods
            .iter()
            .find(|(m, _)| *m == mname)
            .cloned()
        else {
            continue;
        };
        // THE CLASS VARIABLE IS THE HEAD. A method signature is written in the
        // class's scope (`a -> Int`), so substituting `a := []` yields the
        // instance's own type. For a multi-parameter class the variable is
        // applied (`f a`), and the head is applied the same number of times.
        // THE HEAD AS A TYPE. `instance Foldable []` names the LIST constructor,
        // and the method signature says `t a` — so the class variable must
        // become `[] a`, one application of the head. `substitute_class_var`
        // does that by replacing the variable's bare occurrence with the head
        // and its applied occurrence with `head applied to the extra args`; a
        // BARE variable (arity 0) takes the head itself.
        let sig = substitute_class_var(&sig, &class_info.var, head);
        let synthetic = Decl::Eval {
            module: *module,
            name: mname.clone(),
            body: body.clone(),
            where_decls: Vec::new(),
            sig: Some(sig),
            bang: false,
            wrote_params: true,
            span: body.span(),
        };
        // THE BODY IS TYPED HERE, ONCE, IN ITS OWN MODULE, under the class's
        // signature (§4.3.1) — the same ascription any `name :: T; name = e`
        // gets. This is where `length`'s `0`/`1` become `Int`.
        let _ = ctx.final_pass;
        infer_decl_body(ctx, &synthetic)?;
    }
    Ok(())
}

/// Replace the class variable in a method signature with the instance head.
///
/// `a -> Int` with `a := []` becomes `[] -> Int`; a multi-parameter class's
/// `f a -> Int` with the head `Tuple2 X` becomes `Tuple2 X a -> Int` — the
/// variable is applied the same number of times it is under `f`.
fn substitute_class_var(
    te: &crate::ast::TypeExpr,
    var: &str,
    head: &crate::ast::TypeExpr,
) -> crate::ast::TypeExpr {
    use crate::ast::TypeExpr;
    match te {
        TypeExpr::TName(n) if n == var => head.clone(),
        TypeExpr::TName(n) => TypeExpr::TName(n.clone()),
        TypeExpr::TApp(h, args) if h == var => {
            // `f a` with `f := Tuple2 X` is `Tuple2 X a`: the head's own
            // arguments come first, then the variable's. The AST spells an
            // application as `TApp(name, args)`, so this nests the head's
            // application inside the variable's where both are applied.
            let mut all: Vec<TypeExpr> = match head {
                TypeExpr::TApp(_, hargs) => hargs.clone(),
                _ => Vec::new(),
            };
            all.extend(args.iter().map(|a| substitute_class_var(a, var, head)));
            let spelled = match head {
                TypeExpr::TApp(hh, _) => hh.clone(),
                TypeExpr::TName(hh) => hh.clone(),
                other => format!("{other:?}"),
            };
            TypeExpr::TApp(spelled, all)
        }
        TypeExpr::TApp(h, args) => TypeExpr::TApp(
            h.clone(),
            args.iter()
                .map(|a| substitute_class_var(a, var, head))
                .collect(),
        ),
        TypeExpr::TFunc(args, ret) => TypeExpr::TFunc(
            args.iter()
                .map(|a| substitute_class_var(a, var, head))
                .collect(),
            Box::new(substitute_class_var(ret, var, head)),
        ),
        TypeExpr::TForall(vs, inner) => {
            TypeExpr::TForall(vs.clone(), Box::new(substitute_class_var(inner, var, head)))
        }
        TypeExpr::TConstrained(cs, inner) => {
            TypeExpr::TConstrained(cs.clone(), Box::new(substitute_class_var(inner, var, head)))
        }
        TypeExpr::TUnboxedTuple1(a) => {
            TypeExpr::TUnboxedTuple1(Box::new(substitute_class_var(a, var, head)))
        }
        TypeExpr::TUnboxedTuple2(a, b) => TypeExpr::TUnboxedTuple2(
            Box::new(substitute_class_var(a, var, head)),
            Box::new(substitute_class_var(b, var, head)),
        ),
        TypeExpr::TUnboxedTuple3(a, b, c) => TypeExpr::TUnboxedTuple3(
            Box::new(substitute_class_var(a, var, head)),
            Box::new(substitute_class_var(b, var, head)),
            Box::new(substitute_class_var(c, var, head)),
        ),
    }
}

/// The instance-registry key of an instance HEAD.
///
/// `instance C (Tuple2 Int Int)` names a full application and keys by its
/// spelling; `instance C T` names a constructor and keys by its name — the same
/// identity `register_decls_into` used when it recorded the instance.
fn head_name_of(head: &crate::ast::TypeExpr) -> String {
    match head {
        crate::ast::TypeExpr::TName(n) => n.clone(),
        crate::ast::TypeExpr::TApp(h, args) => {
            let inner: Vec<String> = args.iter().map(head_name_of).collect();
            if inner.is_empty() {
                h.clone()
            } else {
                format!("{h} {}", inner.join(" "))
            }
        }
        _ => String::new(),
    }
}

/// The type variables a definition's scheme QUANTIFIES.
///
/// The starting point is [`free_vars_quantified`] (the body's free variables
/// minus those free in the enclosing environment), restricted by the
/// **monomorphism restriction** (Haskell 2010 §4.5.5): a SIMPLE PATTERN
/// BINDING — one with no parameter list (`v = …`, `v = \x -> …`) — whose
/// inferred type carries a CLASS CONSTRAINT is not generalized.
///
/// The consequence is the one §4.5.5 is for: the constrained variable stays
/// ONE variable shared by every binding in the group (`main = double` sees the
/// SAME variable rather than a fresh instantiation), so stage 3's defaulting
/// applies to a type the whole group agrees on. `instantiate` freshens only
/// quantified variables, which is what makes the sharing automatic.
///
/// A FUNCTION binding (`add2 a b = a + b`) has a parameter list and is
/// generalized normally, so it stays `Num a => a -> a -> a` and applies at
/// whatever type its call sites demand.
fn quantified_vars(
    ctx: &Ctx,
    decl: &Decl,
    resolved: &ArrowTy,
    selections: &[DictSelection],
) -> Vec<TypeVarId> {
    let mut vars = free_vars_quantified(ctx, resolved);
    // §4.5.5 applies ONLY to a binding with no explicit signature. The Report
    // states the restriction for a group whose bindings have none: an
    // annotation is the programmer SAYING what the type is, so generalising it
    // needs no permission. GHC 9.10.3 measured:
    //
    //   bare = 1                  → Integer          (restriction applies)
    //   h :: Num b => b; h = 1    → forall b. Num b => b
    //   h :: Double; h = 1        → Double
    //
    // Without this guard `h` stayed a shared monomorphic variable and stage 3
    // defaulted it to `Integer`, so `(h :: Integer, h :: Double)` — legal in
    // one GHC program — was a rejection here.
    if decl.sig().is_none() && !decl.wrote_params() {
        // §4.5.5 applies to a SIMPLE PATTERN BINDING — `v = …`, and also
        // `v = \x -> …`, because a λ on the right-hand side does not turn the
        // binding into a function binding. That is the Report's distinction
        // between `pat` and `funlhs`, and it is why `decl.wrote_params()` — not
        // the arity — is what this guard reads: after Task 10a every definition
        // with parameters carries them as the body's λ-nest, so `f x = e` and
        // `f = \x -> e` have the SAME arity and only the spelling tells them
        // apart. Measured on GHC 9.10.3 (compiled module, two incompatible
        // call-site types): `double = \x -> x * 2.0` is monomorphic (error)
        // while `double x = x * 2.0` generalises (legal).
        // The definition's own constrained variables: every residual whose class
        // variable its type mentions.
        //
        // Both sides must be read at the SAME stage. `own` is resolved through
        // the substitution, so a residual's `r.var` has to be resolved too —
        // comparing a raw id against resolved ids missed every variable an
        // earlier unification had already chained, and the guard silently did
        // nothing (measured: `double = \x -> x * 2.0` kept a quantified `Var(7)`
        // and generalised, which §4.5.5 forbids).
        let own = value_free_vars(&resolved.vty, &ctx.subst);
        // A deferred residual is still a real constraint: it was moved aside
        // for module-wide §4.5.5 defaulting, not solved. A simple pattern
        // binding whose type shares a constrained monomorphic variable with an
        // earlier binding (`(a, b) = (1.0, 2.0); x = a + b`) must NOT
        // generalise that variable — doing so made `x` a fresh `Num a`
        // defaulted to `Integer` instead of sharing the `Fractional` variable
        // the literals created (GHC defaults it to `Double`).
        let mut constrained: HashSet<TypeVarId> = ctx
            .residual
            .iter()
            .chain(ctx.deferred_defaults.iter())
            .filter_map(|r| match ctx.subst.resolve_value(&ValueTy::Var(r.var)) {
                ValueTy::Var(v) | ValueTy::TyConVar(v) => Some(v),
                _ => None,
            })
            .filter(|v| own.contains(v))
            .collect();
        // A SELECTION UNDER A FREE VARIABLE IS A CONSTRAINT TOO.
        //
        // §4.5.5's point is that a monomorphic binding's variables are shared
        // with the group, so one dictionary choice serves every use. A deferred
        // call states that in `ctx.residual`, but a call whose dictionary WAS
        // found does not: `arr :: (b -> c) -> a b c` dispatches immediately at
        // `Arrow (MyKleisli m)`, recording `Con(MyKleisli, [Var(m)])` while `m`
        // is still open. Generalising `m` there makes the choice look final.
        //
        // MEASURED (OD-179): `lifted = apply (arr (\x -> x * 2.0)) 3.0` had
        // exactly that selection and was generalised as `vars = [41, 43]`;
        // GHC 9.10.3 infers `lifted :: MyKleisli Maybe Double Double` from
        // `probe`'s `case`, i.e. the two declarations SHARE `m`.
        for v in selections
            .iter()
            .flat_map(|sel| value_free_vars(&sel.evidence, &ctx.subst))
        {
            if own.contains(&v) {
                constrained.insert(v);
            }
        }
        vars.retain(|v| !constrained.contains(v));
    }
    vars
}

/// Re-resolve every scheme in `decls` through the substitution after stages 2
/// and 3.
///
/// The second inference pass builds each scheme from the body type it just
/// inferred, which is BEFORE defaulting runs (defaulting needs the whole group
/// inferred to know which variables are ambiguous). Defaulting then binds a
/// variable the scheme carries, so the stored type must be resolved again or a
/// caller sees `a` where the answer is `Integer`.
fn refresh_group_schemes(ctx: &mut Ctx, decls: &[Decl]) {
    for decl in decls {
        if decl.is_type_declaration() {
            continue;
        }
        let Some(scheme) = ctx.decls.get(decl.name()).cloned() else {
            continue;
        };
        let resolved = ctx.subst.apply(&scheme.ty);
        // This pass exists to re-resolve the type after defaulting, and it must
        // not be a BACK DOOR around the monomorphism restriction. A simple
        // pattern binding — no signature, no written parameter list — keeps the
        // quantification §4.5.5 decided for it, so its variable is NOT
        // re-generalised here; only a binding the restriction does not cover
        // takes a freshly computed (possibly larger) quantified set.
        //
        // Without this, `double = \x -> x * 2.0` was re-generalised right after
        // `quantified_vars` had correctly left it monomorphic, and the program
        // used at two incompatible types compiled instead of being rejected
        // (GHC 9.10.3 rejects it).
        let vars = if decl.sig().is_none() && !decl.wrote_params() {
            scheme.vars
        } else {
            free_vars_quantified(ctx, &resolved)
        };
        ctx.decls.insert(
            decl.name().to_string(),
            Scheme {
                vars,
                ty: resolved,
                ..scheme
            },
        );
    }
}

/// **Stage 2 — discharge.** For every residual class constraint whose class
/// variable unification has made CONCRETE, find the instance.
///
/// This is deliberately its own stage with its own error. Unification already
/// SUCCEEDED by the time a variable is concrete — `x :: Int; x == 1.0` unified
/// the literal's variable with `Int`, and that unification is WHERE `Int` came
/// from — so reporting the missing `Fractional Int` as a unification failure
/// would name the wrong stage and send the reader to the wrong equation. GHC's
/// own words are `No instance for 'Fractional Int'`.
///
/// Constraints whose variable is still unresolved stay in the store for stage
/// 3. Constraints the body's GIVEN context witnesses are left as dictionaries:
/// the witness IS the instance, and there is no concrete type to look up.
fn discharge_residuals(ctx: &mut Ctx) -> Result<(), CompileError> {
    let given_ids: Vec<TypeVarId> = ctx.given.iter().filter_map(|g| g.id).collect();
    let mut kept: Vec<Residual> = Vec::new();
    for r in std::mem::take(&mut ctx.residual) {
        let solved = ctx.subst.resolve_value(&ValueTy::Var(r.var));
        match solved {
            ValueTy::Var(id) => {
                // Still unresolved: stage 3's business, unless the body's GIVEN
                // context witnesses it (the incoming dictionary IS the instance).
                if !given_ids.contains(&id) {
                    kept.push(Residual { var: id, ..r });
                }
            }
            // A dictionary is compiler-side evidence, not a type an instance is
            // declared for: nothing to look up.
            ValueTy::Dict(_) => {}
            concrete => {
                // A FUNCTION type is never an instance head, and no later stage
                // can make it one: a class variable unifying with `a -> a`
                // stays a function whatever its components become. So the
                // instance question is already final, and asking it now is what
                // rejects `n :: Num a => a -> a; n = 1` — the literal is typed
                // at the REMAINING result `a -> a`, giving `Num (a -> a)`, and
                // GHC reports exactly `Could not deduce ‘Num (a -> a)’`
                // (measured). Deferring it instead let the definition compile
                // with a signature it contradicts.
                if matches!(concrete, ValueTy::Thunk(..)) {
                    return Err(CompileError::Type {
                        msg: format!(
                            "no instance of `{}` for type `{}`",
                            r.class,
                            ctx.env.type_spelling(&concrete)
                        ),
                        span: r.span,
                    });
                }
                // A structure whose COMPONENTS are still variables (`Tuple2 a b`
                // before its fields default) is not a concrete type yet: stage 3
                // may still fix it, so a missing instance here is not the final
                // answer. Deferring is what lets `Ix (Tuple2 Integer Integer)`
                // become reachable after defaulting.
                //
                // But deferring is only sound when the HEAD still admits an
                // instance. `instance Fractional (IO a)` cannot exist — the
                // registry keys no instance under `IO` at all — so waiting for
                // `a` to become concrete can never change the answer, and GHC
                // 9.10.3 rejects the declaration outright (`No instance for
                // 'Fractional (IO a)'`, measured for `f :: IO a; f = 0.1` and
                // equally for `Maybe a`, `[a]`). The head is DECISIVE: if no
                // instance is keyed by it, the question is already final.
                if contains_unresolved(&concrete, &ctx.subst) {
                    let head_admits = ctx.env.type_name_of_vty(&concrete).is_some_and(|head| {
                        ctx.env
                            .instance_of(&r.class, head.as_str(), ctx.module)
                            .is_some()
                    });
                    if head_admits {
                        kept.push(r);
                        continue;
                    }
                    return Err(CompileError::Type {
                        msg: format!(
                            "no instance of `{}` for type `{}`",
                            r.class,
                            ctx.env.type_spelling(&concrete)
                        ),
                        span: r.span,
                    });
                }
                // INSTANCE METHOD BODIES ask a GLOBAL question (Haskell 2010
                // §4.3.2). `length xs = foldlOverList … 0 …` is written in
                // `Data.Foldable`, which does not import the Prelude — but the
                // body's `Int` came from the CLASS's signature, not from
                // anything the writing module could see, and a module cannot
                // hide or import an instance. MEASURED: asking the §5.5.2
                // visibility question here reported `no instance of Num for type
                // Int` for the Prelude's own `length`.
                let instance_key = ctx.env.type_name_of_vty(&concrete).unwrap_or_default();
                let has_instance = if ctx.in_instance_body {
                    ctx.env.any_instance_of(&r.class, &instance_key)
                } else {
                    ctx.env.instance_exists(&r.class, &concrete, ctx.module)
                };
                if !has_instance {
                    return Err(CompileError::Type {
                        msg: format!(
                            "no instance of `{}` for type `{}`",
                            r.class,
                            ctx.env.type_spelling(&concrete)
                        ),
                        span: r.span,
                    });
                }
                // Unification already fixed this variable; record the instance
                // it demands so lowering converges on the SAME answer instead of
                // re-deriving one from its own coarser static type.
                //
                // A LITERAL's constraint is exempt: its dictionary is never
                // consulted, because lowering builds the literal from the
                // CONSTRUCTOR its type names (`D# 1.0##`, `I# 42#`, `IS 42#` —
                // measured on GHC 9.10.3) using the payload in `literal_tys`.
                // Writing it here would put a slot in the table that no code
                // path reads — and `main = 1.0`, which GHC compiles to nothing
                // but `D# 1.0##`, would advertise a dictionary it never uses.
                // Stage 3 already applies this exemption (`defaulted_any`); the
                // two stages must agree on it.
                if !r.literal {
                    ctx.dict_selections.push(DictSelection {
                        span: r.span,
                        class: r.class.clone(),
                        evidence: concrete,
                    });
                }
            }
        }
    }
    ctx.residual = kept;
    Ok(())
}

/// **Stage 3 — default.** For every variable still unresolved at this binding
/// group's close, apply Haskell 2010 §4.3.4's defaulting rule with the list
/// `default (Integer, Double)`.
///
/// The rule is the Report's, in order:
///
/// 1. the variable must be AMBIGUOUS — absent from the types this group's
///    bindings actually have. A variable a signature or an annotation fixed is
///    not ambiguous, so it is never defaulted; that half of the boundary is
///    enforced by [`group_type_vars`], which collects exactly the variables the
///    group's own types mention.
/// 2. every constraint on it must be a STANDARD class, and at least one must be
///    numeric (`Num`/`Fractional`). A variable constrained only by a user class
///    has no default and is reported `Ambiguous type variable`, exactly as GHC
///    reports it.
/// 3. the candidates `Integer` then `Double` are tried in order, and the FIRST
///    that satisfies EVERY constraint wins. `Integer` has no `Fractional`
///    instance, so a fractional literal selects `Double`; `1 + 2` selects
///    `Integer`, because `Integer` comes first and does satisfy `Num`.
///
/// A variable no candidate satisfies is genuinely ambiguous: it can neither be
/// defaulted nor discharged, so it is reported.
/// The definition a GENUINE reference was made to, when its scheme mentions the
/// ambiguous variable `id`.
///
/// This exists so a diagnostic can print the WHOLE scheme: a single variable
/// spelled alone always renders as `a` (the name generator starts there for a
/// one-element map), so "Ambiguous type variable `a`" cannot say whether `a` is
/// an index, an element or a container. GHC prints the shape —
/// ``Relevant bindings include g :: Array i0 e -> i0 -> e`` — and so does this.
///
/// `None` when the variable comes from somewhere other than a reference
/// (`at`'s body has no such binding), in which case the caller keeps its plain
/// message.
fn constrained_reference_of(
    ctx: &Ctx,
    id: TypeVarId,
    group: &HashSet<String>,
    classes: &[(String, Span, bool, Option<String>)],
) -> Option<(String, String)> {
    // A REFERENCE'S variable is a fresh instantiation, so it appears in no
    // `ctx.decls` entry; the DEMAND records which definition was named, and
    // that is the scheme to print.
    //
    // `ctx.residual` is EMPTY here: the stage MOVED every demand into `classes`
    // (`std::mem::take`) before this question is asked — measured, looking in
    // `ctx.residual` answered `None` while `classes` carried `Some("at")`.
    let named: Option<String> = classes.iter().find_map(|(_, _, _, from)| from.clone());
    if let Some(n) = named {
        if let Some(scheme) = ctx.decls.get(&n) {
            // SEED THE REFERENT'S OWN VARIABLE, not the copy.
            //
            // `id` is the FRESH variable instantiation made (`Var(13)` for
            // `at`'s `Var(8)`), so it occurs nowhere in the referent's scheme
            // and seeding it spelled the whole thing from `a`. The scheme's
            // CONSTRAINTS name the variable the demand is about — `at`'s is
            // `[("Ix", 8)]` — so that is what gets the marker.
            let about_var = scheme
                .constraints
                .iter()
                .find(|(c, _)| classes.iter().any(|(cc, _, _, _)| cc == c))
                .map(|(_, v)| *v);
            let mut ordering: HashMap<TypeVarId, String> = HashMap::new();
            if let Some(v) = about_var {
                ordering.insert(v, "i".to_string());
            }
            let spelled = ctx
                .env
                .type_spelling_named_public(&scheme.ty.vty, &mut ordering);
            return Some((n, spelled));
        }
    }
    let mut names: Vec<&String> = group.iter().collect();
    names.sort();
    for name in names {
        let Some(scheme) = ctx.decls.get(name) else {
            continue;
        };
        if !scheme.vars.contains(&id) {
            continue;
        }
        // Spell the scheme with THIS variable as its first letter, so the
        // position it occupies is readable: `Array a b -> a -> b`.
        let mut ordering: HashMap<TypeVarId, String> = HashMap::new();
        ordering.insert(id, "i".to_string());
        let spelled = ctx
            .env
            .type_spelling_named_public(&scheme.ty.vty, &mut ordering);
        return Some((name.clone(), spelled));
    }
    None
}

fn default_residuals(
    ctx: &mut Ctx,
    group: &HashSet<String>,
    deferred_position: Option<&ValueTy>,
) -> Result<bool, CompileError> {
    if ctx.residual.is_empty() {
        return Ok(false);
    }
    // Rule 1's input: the variables the group's own types mention.
    let fixed = group_type_vars(ctx, group);
    let mut defaulted_any = false;
    // Group the residuals by variable, preserving first-seen order so a
    // diagnostic names the first use site.
    let mut order: Vec<TypeVarId> = Vec::new();
    let mut by_var: HashMap<TypeVarId, Vec<(String, Span, bool, Option<String>)>> = HashMap::new();
    // Constraints whose variable unification already solved to a STRUCTURE
    // (`[1.0, [1.0]]` binds the first literal's `a` to `List b`). They are not
    // this stage's business — there is no variable left to default — but they
    // are NOT discharged either: their structure may still contain a variable
    // that the loop below defaults, and that is what turns `List b` into the
    // `List Integer` stage 2 must then reject. Dropping them here (as this
    // stage used to) swallowed the constraint entirely and let a mixed-type
    // list literal compile.
    let mut carried: Vec<Residual> = Vec::new();
    let mut deferred_residuals: Vec<Residual> = Vec::new();
    for r in std::mem::take(&mut ctx.residual) {
        // Re-resolve: an earlier default in this same pass may have solved it.
        match ctx.subst.resolve_value(&ValueTy::Var(r.var)) {
            ValueTy::Var(id) => {
                if !by_var.contains_key(&id) {
                    order.push(id);
                }
                by_var
                    .entry(id)
                    .or_default()
                    .push((r.class, r.span, r.literal, r.from));
            }
            // A dictionary witness needed no instance lookup (see stage 2).
            ValueTy::Dict(_) => {}
            // A structure: hand it back for the caller's re-discharge.
            _ => carried.push(Residual { var: r.var, ..r }),
        }
    }
    ctx.residual = carried;
    // Variables an enclosing position may still solve keep their demand: the
    // enclosing group's own `default_residuals` (or the program's final pass)
    // is where they are spent. The demands travel WITH their classes, not as
    // empty-class markers: dropping the classes lost both the instance lookup
    // and the `dict_selections` entry for the deferred variable.
    for id in order {
        let classes = by_var.remove(&id).unwrap_or_default();

        let first_span = classes
            .first()
            .map(|(_, s, _, _)| *s)
            .unwrap_or(Span::new(0, 0));
        // Rule 1: a variable the group's own types mention is not ambiguous.
        if fixed.contains(&id) {
            continue;
        }
        // Rule 1': a variable that an ENCLOSING position's expected type can
        // still solve is not ambiguous YET. Haskell 2010 §4.4.1.2 generalises a
        // `let` only when nothing in the context constrains it, so
        // `f :: Int; f = let a = 1 in a + 1` must NOT default `a` inside the
        // group: the position fixes it. Deferring is safe because the enclosing
        // group runs its own `default_residuals`, and the program's final pass
        // (`infer_module`) spends whatever is left.
        //
        // `deferred_position` is the expectation the ENCLOSING expression is
        // being typed against; it is empty at the top level, where nothing can
        // solve the variable afterwards.
        if deferred_position.is_some_and(|exp| {
            let e = ctx.subst.resolve_value(exp);
            // The enclosing position can solve this variable through the `let`
            // BODY (`f :: Int; f = let a = 1 in a + 1`), so an expectation
            // that is CONCRETE — or mentions the variable — defers it. Only a
            // `None` position (the top level, where nothing follows) lets the
            // defaulting happen here.
            !matches!(
                e,
                ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
            ) || value_free_vars(&e, &ctx.subst).contains(&id)
        }) {
            deferred_residuals.extend(classes.into_iter().map(|(class, span, literal, from)| {
                Residual {
                    class,
                    var: id,
                    span,
                    literal,
                    from,
                }
            }));
            continue;
        }
        // Rule 2: defaulting is the Report's rule for an AMBIGUOUS variable
        // constrained by the STANDARD classes (§4.3.4's `P` is the Prelude's
        // class set). A USER class is not in that set, so a default candidate —
        // however well it happens to fit — is not a default. The constraint
        // need not be `Num`/`Fractional`: `f x y = x <= y` applied at two
        // literals is `Ord a`, and GHC 9.10.3 ANSWERS `True` for it by
        // defaulting `a` to `Integer`, because the candidates are numeric TYPES
        // and only the constraint SET has to be standard.
        //
        // §4.3.4 states defaultability as a property of the VARIABLE, and it
        // has THREE conditions, all of which must hold:
        //
        //   1. `v` appears only in constraints of the form `C v`;
        //   2. AT LEAST ONE of those classes is numeric (Num or a subclass);
        //   3. ALL of those classes are Prelude or standard-library classes.
        //
        // Condition 3 is what this check implements, and it is the only one that
        // can be decided HERE: the other two are about the INSTANTIATION of the
        // variable, which is later. Measured against GHC 9.10.3
        // (`-Wtype-defaults` reports exactly the variables that get defaulted):
        //
        //   (Eq i)         alone  → GHC: Ambiguous type variable
        //   (Ord i)        alone  → GHC: Ambiguous
        //   (Show i)       alone  → GHC: Ambiguous
        //   (Enum i)       alone  → GHC: Ambiguous
        //   (Bounded i)    alone  → GHC: Ambiguous
        //   (Ix i)         alone  → GHC: Ambiguous
        //   (Show i, Num i)       → GHC: defaults (warning names BOTH classes)
        //   (Eq i,   Num i)       → GHC: defaults
        //   (Ix i,   Num i)       → GHC: defaults; the dictionary chosen is
        //                                 `$fIxInteger` — the choice is
        //                                 informed BY the type, never the cause
        //                                 of it
        //
        // So `Ix` belongs in the standard set (it is a Prelude class) and `Ord`
        // belongs there too, but NEITHER licenses a default on its own: the
        // numeric class in the set does. Removing `Ix` to "stop a class choosing
        // a type" was measured as 48 new test failures — the dictionary was
        // never choosing anything; it is only CHECKED against the candidate the
        // numeric class already picked.
        let all_standard = classes.iter().all(|(c, _, _, _)| {
            matches!(
                c.as_str(),
                "Num" | "Fractional" | "Eq" | "Ord" | "Show" | "Enum" | "Real" | "Integral" | "Ix"
            )
        });
        // Condition 2 — "at least one of those classes is numeric" — is the one
        // that decides a NON-numeric set, and it has to be enforced, because
        // condition 3 alone accepts `{Eq}`, `{Show}`, `{Ix}`. Measured against
        // GHC 9.10.3:
        //
        //   k i = (i == i, i)
        //   main = print (fst (k (error "x")))        → REFUSED: Ambiguous type
        //                                               variable 'b0' ...
        //                                               (Eq b0) from being solved
        //   main = print (fst (k 1))                  → ACCEPTED (Num present)
        //   main = print (fst (k (1 :: Int)))         → ACCEPTED (type pinned)
        //   k i = (show i, i); fst (k (error "x"))    → REFUSED (Show only)
        //
        // `error "x"` is what makes the first row ambiguous: it supplies no
        // `Num`, so `{Eq}` is the whole set. The asymmetry is the rule — a
        // numeric class licenses the default, a non-numeric one does not.
        //
        let any_numeric = classes.iter().any(|(c, _, _, _)| {
            matches!(
                c.as_str(),
                "Num" | "Fractional" | "Real" | "Integral" | "RealFrac" | "Floating" | "RealFloat"
            )
        });
        // A variable that this group is ABOUT TO GENERALISE keeps its
        // constraint in the scheme: nothing is ambiguous yet, and the call site
        // is where it must be discharged (or refused). `g = at` is the measured
        // case — its constraint lives on to a use, and lowering gives the
        // precise "cannot use ... without applying it" diagnostic.
        let generalised_here = ctx
            .decls
            .iter()
            .filter(|(n, _)| group.contains(n.as_str()))
            .any(|(_, sc)| sc.vars.contains(&id));
        if all_standard && !any_numeric && !fixed.contains(&id) && !generalised_here {
            // NAME THE DEFINITION AND ITS SCHEME, not a lone variable.
            //
            // `type_spelling(&ValueTy::Var(id))` is asked about ONE id, so its
            // name generator always starts at `a`: MEASURED, `spelling(8)` and
            // `spelling(10)` of `at`'s `(Array i e)` are BOTH `"a"`, because
            // each call gets a fresh `HashMap`. A message built that way cannot
            // show which POSITION the variable occupies. GHC does show it:
            //
            //   Ambiguous type variable 'i0' arising from a use of 'at'
            //   Relevant bindings include g :: Array i0 e -> i0 -> e
            //
            // `constrained_reference_of` recovers the definition whose scheme
            // mentions this variable, so the message prints the whole shape
            // with the variable seeded as `i` — its role becomes visible.
            let about = match constrained_reference_of(ctx, id, group, &classes) {
                Some((n, spelled)) => format!(
                    " — arising from a use of `{n}`, whose scheme is `{spelled}` (the \
                     variable marked `i`), and `{n}` was used without applying it"
                ),
                None => String::new(),
            };
            return Err(CompileError::Type {
                msg: format!(
                    "Ambiguous type variable: `{}` is constrained by `{}` but none of those \
                     classes is numeric, so no default applies{}",
                    ctx.env.type_spelling(&ValueTy::Var(id)),
                    classes
                        .iter()
                        .map(|(c, _, _, _)| c.as_str())
                        .collect::<Vec<_>>()
                        .join("`, `"),
                    about
                ),
                span: first_span,
            });
        }
        // Rule 2' applies WITHIN rule 2: the standard-class check above gates
        // it, so a candidate satisfying a user class is still not a default.
        // This gate must come first — running the candidate search before the
        // filter let a user class with an `Integer` instance be "defaulted"
        // silently, which the Report does not allow and GHC does not do:
        //
        //   mk :: ProbeIx i => (i, i) -> Double -> Double
        //   main = mk (0, 9) 0.0     -- + instance ProbeIx Integer
        //     → GHC: Ambiguous type variable 'i0'   (OD-50)
        //
        // When the classes ARE standard, a candidate that satisfies them all is
        // exactly "collect the constraints, then choose a type that has them
        // all": `Monoid`+`Fractional` both hold at `Double`, so
        // `mappend mempty 3.5` defaults instead of being refused.
        if !all_standard {
            // NAME THE DEFINITION AND ITS SCHEME, not a lone variable.
            //
            // `type_spelling(&ValueTy::Var(id))` is asked about ONE id, so its
            // name generator always starts at `a`: MEASURED, `spelling(8)` and
            // `spelling(10)` of `at`'s `(Array i e)` are BOTH `"a"`, because
            // each call gets a fresh `HashMap`. A diagnostic built that way
            // cannot show which POSITION the variable occupies, and GHC does
            // show it:
            //
            //   Ambiguous type variable 'i0' arising from a use of 'at'
            //   Relevant bindings include g :: Array i0 e -> i0 -> e
            //
            // `constrained_reference_of` recovers the definition whose scheme
            // mentions this variable, so the message can print the whole shape —
            // where the variable's role is visible — instead of one letter.
            let (context, scheme) = match constrained_reference_of(ctx, id, group, &classes) {
                Some((n, sc)) => (
                    format!(" arising from a use of `{n}`, whose scheme is `{sc}`"),
                    n,
                ),
                None => (String::new(), String::new()),
            };
            let _ = scheme;
            return Err(CompileError::Type {
                msg: format!(
                    "Ambiguous type variable: `{}` is constrained by `{}` but no default applies{}\
                     — nothing here fixes it, so apply the definition where its class variable can be solved",
                    ctx.env.type_spelling(&ValueTy::Var(id)),
                    classes
                        .iter()
                        .map(|(c, _, _, _)| c.as_str())
                        .collect::<Vec<_>>()
                        .join("`, `"),
                    context
                ),
                span: first_span,
            });
        }
        // Rule 3: `default (Integer, Double)`, first candidate satisfying all.
        let chosen = ["Integer", "Double"].into_iter().find(|cand| {
            match ctx.env.vty_of_name_in(cand, ctx.module) {
                Some(ty) => classes
                    .iter()
                    .all(|(c, _, _, _)| ctx.env.instance_exists(c, &ty, ctx.module)),
                None => false,
            }
        });
        let Some(cand) = chosen else {
            return Err(CompileError::Type {
                msg: format!(
                    "Ambiguous type variable: `{}` has no instance among the default candidates                      (Integer, Double)",
                    ctx.env.type_spelling(&ValueTy::Var(id))
                ),
                span: first_span,
            });
        };
        let ty = ctx
            .env
            .vty_of_name_in(cand, ctx.module)
            .expect("the chosen candidate is a registered type");
        unify_value(&ctx.env, &ValueTy::Var(id), &ty, &mut ctx.subst, first_span)?;
        defaulted_any = true;
        // Lowering reads the answer from the recorded dictionaries, so record
        // the defaulted instance at EVERY use site of this variable. A site with
        // no entry would make lowering re-derive the instance from its own
        // coarser static type — the second judgement this stage exists to avoid.
        //
        // A variable that several classes share (`Ix` and its `Ord`/`Eq`
        // superclasses are separate classes over one `i`) is recorded once per
        // class, and the INSTANCE must exist for each: `Ix Integer` implies
        // `Ord Integer` here because the derived/registered sets agree.
        // Same exemption as stage 2: a literal's conversion target is a kernel
        // payload (`literal_tys`), not a table entry. Writing one would make
        // `main = 1.0` advertise four dictionaries nothing reads. A variable
        // with at least one METHOD constraint keeps its entry — that is a real
        // use — and it is recorded under each class it must satisfy.
        for (class, span, literal, _) in &classes {
            if *literal {
                continue;
            }
            ctx.dict_selections.push(DictSelection {
                span: *span,
                class: class.clone(),
                evidence: ty.clone(),
            });
        }
    }
    ctx.residual.extend(deferred_residuals);
    Ok(defaulted_any)
}

/// Whether `t` still mentions a type variable anywhere inside it.
fn contains_unresolved(t: &ValueTy, subst: &Subst) -> bool {
    let t = subst.resolve_value(t);
    match &t {
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..) | ValueTy::Forall(_) => true,
        ValueTy::Con(_, _, args) => args.iter().any(|a| contains_unresolved(a, subst)),
        ValueTy::Thunk(a, r) => contains_unresolved(a, subst) || contains_unresolved(r, subst),
        _ => false,
    }
}

/// Every type variable the current binding group's own types MENTION — the
/// parameter types and inferred result types of its definitions.
///
/// Stage 3 defaults only a variable ABSENT from this set (§4.3.4's `tv`/`tvs`
/// conditions in their simplest form): a variable here is part of a binding's
/// meaning, so it is the signature's or the body's to fix, never an ambiguity to
/// resolve by picking a type.
fn group_type_vars(ctx: &Ctx, group: &HashSet<String>) -> HashSet<TypeVarId> {
    let mut out = HashSet::new();
    // ONLY THIS GROUP'S schemes (Haskell 2010 §4.5.5: the variables FREE IN THE
    // TYPES OF THE GROUP being generalised).
    //
    // `ctx.decls` is EVERY VISIBLE scheme — not just the group's. That includes
    // the Prelude, which §5.6.1 imports into every module: its definitions are
    // in scope and their schemes are legitimately part of the environment. So
    // the distinction here is NOT "another module"; it is GROUP MEMBERSHIP, and
    // an imported name is simply not a member.
    //
    // MEASURED, and the reason this filter exists: the Prelude's
    // `flip :: (a -> b -> c) -> b -> a -> c` holds `vars=[129,128,130]`, and
    // while the program was typed all three resolved through the shared
    // substitution to the program's `Var(110)` — the element type its `==`
    // compares. Counting them marked `Var(110)` "fixed" (present in the
    // group's own types), so `default_residuals` skipped it, the
    // `Eq (Array i e)` context's `Eq e` was never discharged, and the recorded
    // evidence stayed `Eq (Array (Tuple2 Var Var) Var)` — the "argument type is
    // not concrete" refusal (OD-178).
    //
    // The quantifiers of a scheme that is not a group member belong to whatever
    // call site instantiated them; that they currently share an id with a live
    // variable is an artefact of one substitution, not a statement that the
    // variable is already determined. This keeps the OTHER direction intact: a
    // group member's own generalisation (`foo x = x + x` → `Num a => a -> a`)
    // still fixes its variable, which is what lets `bar = foo 42` default it to
    // `Integer` at the use site instead of pinning it at the definition.
    for (name, scheme) in ctx.decls.iter().filter(|(n, _)| group.contains(n.as_str())) {
        // A binder this group is generalizing is not yet part of the enclosing
        // environment: the group IS what is being typed, so its own inferred
        // type cannot make its variables unambiguous. Counting it would mean
        // `main = 1 + 2` could never be defaulted — its own scheme would be the
        // very thing that "fixes" it.
        //
        // The exception is the MONOMORPHISM RESTRICTION (§4.5.5): a SIMPLE
        // PATTERN BINDING (`v = …`, no written parameter list) that was NOT
        // generalized — its type still carries an unquantified variable — has
        // its variables discharged at its own close. A FUNCTION binding
        // (`f x = …`) is generalized normally and is part of the environment.
        //
        // The test is `wrote_params`, NOT `lam_count`: §4.5.5 draws the line
        // between `pat` and `funlhs`, and `double = \x -> x * 2.0` is the
        // FORMER spelled with a lambda — it has a λ (so `lam_count == 1`) yet
        // the restriction applies. Reading `lam_count` here treated its
        // variable as part of the environment, so it was never defaulted and
        // the scheme stayed `a -> a` where GHC 9.10.3 measures
        // `Double -> Double` (measured: `double = \x -> x * 2.0` is
        // monomorphic, `double x = x * 2.0` generalises).
        if group.contains(name) && !scheme.wrote_params {
            continue;
        }
        for v in value_free_vars(&scheme.ty.vty, &ctx.subst) {
            out.insert(v);
        }
    }
    for at in ctx.locals.values() {
        for v in value_free_vars(&at.vty, &ctx.subst) {
            out.insert(v);
        }
    }
    out
}

/// Resolve a definition's parameter types through the substitution.
///
/// Called after a body is inferred: a parameter the body constrained
/// (`x + 1.0` → `Double`, `length x` → `List a`) resolves to its concrete type,
/// while a parameter the body never constrains (`f x = x`) stays a structural
/// type variable. Keeping it a variable is what makes the definition's scheme
/// genuinely polymorphic (Haskell 2010 §4.1.2), so lowering's derived
/// `fn_param_tys` and the call-site argument check can tell "accepts
/// anything" apart from "accepts `Double`".
fn resolved_param_tys(ctx: &Ctx, params: &[&Param]) -> Vec<ValueTy> {
    params
        .iter()
        .map(|p| match ctx.locals.get(p.name.as_str()) {
            Some(t) => ctx.subst.resolve_value(&t.vty),
            None => ValueTy::double_ty(&ctx.env),
        })
        .collect()
}

/// The definition's scheme: its generalized value type and the CLASS
/// CONSTRAINTS its signature requires.
///
/// A class-constrained definition takes its scheme from the SIGNATURE: its body
/// was deferred (it has no inferred type of its own), and the signature's
/// argument/result types are exactly the call-site contract. The signature's
/// arity — not `lam_count` — decides the shape, because a multi-parameter
/// definition is stored curried (`Decl::Eval::params` empty, body a λ-chain).
/// An annotated definition reuses the argument types its body was checked
/// against (`body_ty.sig_params`), so the scheme and the lowered parameter
/// registers agree — a `Double` scheme for an `Int`-typed parameter is exactly
/// the divergence this avoids. An unannotated definition carries the parameter
/// types its body was checked against (`body_ty.lambda_param_tys`) — concrete
/// where the body constrained them (`first p = p.x` → `p : Point`), a type
/// variable where it did not (`f x = x` → `a -> a`) — instead of the scalar
/// `Double` default.
///
/// The constraint list comes from the signature's `(C1 a, C2 b) =>` context
/// (empty for an unconstrained definition). Each constraint's type variable is
/// resolved through the substitution, so it is the SAME id the scheme type
/// carries — a caller that later discharges the constraint (passing a
/// dictionary) can rely on the pairing. A constraint whose variable the
/// substitution solved to a concrete type is dropped: it needs no dictionary
/// because it is already determined.
/// Nest a parameter list into a CURRIED `Thunk` chain: `[a, b] -> r` becomes
/// `Thunk([a], [Thunk([b], [r])])`.
///
/// This is the type half of currying. The value half is `lower_fragment`
/// compiling one parameter per fragment, and `emit_call` applying one argument
/// per call; all three must agree, or a call site applies an argument the
/// fragment never binds.
fn curry_thunk(param_tys: &[ValueTy], ret: ValueTy) -> ValueTy {
    let mut ty = ret;
    for p in param_tys.iter().rev() {
        ty = ValueTy::thunk(p.clone(), ty);
    }
    ty
}

fn decl_scheme(
    ctx: &mut Ctx,
    decl: &Decl,
    body_ty: &DefBodyTy,
    lam_count: usize,
) -> Result<(ValueTy, Vec<(String, TypeVarId)>), CompileError> {
    if let Some(sig) = constrained_decl_sig(decl) {
        // The SAME conversion the body was typed under. Converting the signature
        // again allocated fresh ids for its type variables, so the body's class
        // demands hung off variables the scheme never mentioned.
        let (sig_params, sig_ret, vars) = match body_ty.sig_ret.clone() {
            Some(ret) => (body_ty.sig_params.clone(), ret, body_ty.sig_vars.clone()),
            // The body carries no signature conversion (`decl_sig_tys` is lazy
            // about a definition it could not convert), so convert it once.
            None => decl_sig_tys(ctx, sig)?,
        };
        let is_rigid_result = matches!(sig_ret, ValueTy::Var(_) | ValueTy::TyConVar(_));
        let vty = if sig_params.is_empty() {
            sig_ret.clone()
        } else {
            nest_thunk(&sig_params, sig_ret.clone())
        };
        let constraints = scheme_constraints(ctx, sig, &vars);
        // The scheme comes from the SIGNATURE, so the body was never compared
        // with it. A body whose type is a CONCRETE one at a variable-bearing
        // signature has already made the caller's choice: measured on GHC
        // 9.10.3, `i :: Num a => a; i = True` is `Couldn't match 'a' with
        // 'Bool'` and `i = 42.0` is `Could not deduce 'Fractional a'` — the
        // literal's class is not in the declared context, and `Num` does not
        // entail `Fractional`.
        if is_rigid_result {
            let concrete = ctx.subst.resolve_value(&body_ty.ty.vty);
            let is_var = matches!(
                concrete,
                ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..) | ValueTy::Thunk(..)
            );
            // A literal body resolves to the DEFAULTED representation
            // (`Integer`/`Double`); its demand is the class that produced it,
            // checked against the declared context through `entails` so
            // `Fractional a` witnesses `Num a`.
            // The literal's demand may still be a RESIDUAL rather than a
            // concrete type: `i :: Num a => a; i = 42.0` types the body as `a`
            // and records `Fractional a` in the store, because the signature's
            // `Num a` does not supply it. GHC: `Could not deduce
            // 'Fractional a'`. So look at the live residual for a demand on a
            // variable this signature DECLARED.
            let own_vars: Vec<TypeVarId> = body_ty
                .sig_vars
                .values()
                .filter_map(|t| match t {
                    ValueTy::Var(v) | ValueTy::TyConVar(v) => Some(*v),
                    _ => None,
                })
                .collect();
            let residual_demand: Option<String> = ctx
                .residual
                .iter()
                .find(|r| {
                    let v = match ctx.subst.resolve_value(&ValueTy::Var(r.var)) {
                        ValueTy::Var(v) | ValueTy::TyConVar(v) => v,
                        _ => r.var,
                    };
                    own_vars.contains(&v)
                        && !sig_constraints(sig)
                            .iter()
                            .any(|(c, _)| ctx.env.entails(c, &r.class, ctx.module))
                })
                .map(|r| r.class.clone());
            if let Some(class) = residual_demand {
                return Err(CompileError::Type {
                    msg: format!(
                        "the body needs `{class}` at the signature's type variable, but the \
                         declared context does not supply it"
                    ),
                    span: decl.body().span(),
                });
            }
            let demanded: Option<&str> = match &concrete {
                ValueTy::Con(n, _, _) if n.as_str(&ctx.env) == "Integer" => Some("Num"),
                v if ctx.env.is_double_ty(v) => Some("Fractional"),
                _ => None,
            };
            if let Some(class) = demanded {
                let supplied = sig_constraints(sig)
                    .iter()
                    .any(|(c, _)| ctx.env.entails(c, class, ctx.module));
                if !supplied {
                    return Err(CompileError::Type {
                        msg: format!(
                            "the body needs `{class}` at the signature's type variable, but the \
                             declared context does not supply it"
                        ),
                        span: decl.body().span(),
                    });
                }
            } else if !is_var {
                return Err(CompileError::Type {
                    msg: format!(
                        "body of `{}` has type `{}`, but its signature declares `{}`: the \
                         declared variable is the caller's to choose",
                        decl.name(),
                        ctx.env.type_spelling(&concrete),
                        ctx.env.type_spelling(&sig_ret)
                    ),
                    span: decl.body().span(),
                });
            }
        }
        return Ok((vty, constraints));
    }
    let vty = if lam_count == 0 {
        body_ty.ty.vty.clone()
    } else if body_ty.sig_params.len() == lam_count {
        // Signature-driven scheme: the body was typed against these exact
        // argument types, so call sites and lowering agree. CURRIED for the same
        // reason as the recovered branch below.
        curry_thunk(&body_ty.sig_params, body_ty.ty.vty.clone())
    } else if body_ty.lambda_param_tys.len() == lam_count {
        // Recovered parameter types: the types the body was actually checked
        // against (`x + 1.0` → `x : Double`, `p.x` → `p : Point`, an
        // unconstrained `x` → a type variable). Carrying them here — rather
        // than the scalar `Double` fallback — keeps an unannotated definition's
        // polymorphism and gives the call-site argument check the real
        // parameter types.
        //
        // CURRIED, one level per parameter: `f x y = e` IS `\x -> \y -> e`
        // (Haskell 2010 §4.4.3.1), and the fragments are compiled that way too
        // (one argument per call). A FLAT `Thunk([a, b], r)` claims an n-ary
        // function the execution system does not have, so a call site would
        // apply both arguments in one dispatch and the second would be lost.
        curry_thunk(&body_ty.lambda_param_tys, body_ty.ty.vty.clone())
    } else {
        let param_tys: Vec<ValueTy> = (0..lam_count)
            .map(|_| ValueTy::double_ty(&ctx.env))
            .collect();
        curry_thunk(&param_tys, body_ty.ty.vty.clone())
    };
    // An UNSIGNED definition's context is what its body DEMANDED. Reading it
    // from the residuals is what makes `f x = x * 2.0` truly `Fractional a =>
    // a -> a`: without it the scheme carried no constraint, so a call at `Int`
    // discharged nothing and the body's `Fractional` requirement silently
    // vanished (measured: rill answered `2.0` where GHC rejects `Fractional
    // Int`).
    //
    // The scheme's variables are the ones that SURVIVE resolution: a body whose
    // literal defaulted already (`one = 1.0`, where `Var(2)` resolved to
    // `Double`) has no variable for a dictionary to be a parameter of, and
    // recording one put a `Fractional` slot in the table that nothing reads —
    // GHC 9.10.3 emits `D# 1.0##` for that CAF and builds no dictionary.
    let declared = free_vars_quantified(ctx, &ArrowTy { vty: vty.clone() });
    let constraints = inferred_scheme_constraints(ctx, &declared);
    Ok((vty, constraints))
}

/// Resolve an arm/branch body's result value type: a value channel directly,
/// or a bare `Int`/`Double` literal (signal-rate in v1 but value-compatible in
/// value positions).
fn arm_result_vty(
    env: &TypeEnv,
    bt: ArrowTy,
    body: &Expr,
    span: Span,
) -> Result<ValueTy, CompileError> {
    if bt.arity_in() != 0 || bt.arity_out() != 1 {
        return Err(CompileError::Type {
            msg: "branch must be a value expression (0->1 value channel)".into(),
            span,
        });
    }
    match &bt.vty {
        b if b.is_buffer(env) => match body {
            Expr::NumericLit(crate::ast::NumericLit::Integer(_), _) => Ok(ValueTy::int_ty(env)),
            Expr::NumericLit(crate::ast::NumericLit::Fractional(..), _) => {
                Ok(ValueTy::double_ty(env))
            }
            _ => Err(CompileError::Type {
                msg: "branch must be a value expression (0->1 value channel)".into(),
                span,
            }),
        },
        vty => Ok(vty.clone()),
    }
}

/// Collect every free value-type variable id in `t` — a free `Var(v)` /
/// `TyConVar(v)` occurrence or a `TyConApp(v, ..)` head, plus `Func`
/// arguments/results and `Data`·`Newtype`·`App` arguments — resolved through
/// `subst.value_map` and deduplicated. Mirrors [`vty_mentions_tyvar`]'s
/// structure so the two can be cross-checked: a var is free exactly when it is
/// "mentioned" in the unresolved representative.
fn value_free_vars(t: &ValueTy, subst: &Subst) -> Vec<TypeVarId> {
    let mut acc = Vec::new();
    value_free_vars_into(t, subst, &mut acc);
    acc
}

fn value_free_vars_into(t: &ValueTy, subst: &Subst, acc: &mut Vec<TypeVarId>) {
    match t {
        ValueTy::Var(_) | ValueTy::TyConVar(_) => {
            // Follow the substitution chain; a var bound to a concrete type
            // contributes nothing (its free vars were resolved away).
            match subst.resolve_value(t) {
                ValueTy::Var(v) | ValueTy::TyConVar(v) => {
                    if !acc.contains(&v) {
                        acc.push(v);
                    }
                }
                other => value_free_vars_into(&other, subst, acc),
            }
        }
        ValueTy::TyConApp(f, args) => {
            if let ValueTy::TyConVar(rf) = subst.resolve_value(&ValueTy::TyConVar(*f)) {
                if !acc.contains(&rf) {
                    acc.push(rf);
                }
            }
            for a in args {
                value_free_vars_into(a, subst, acc);
            }
        }
        ValueTy::Thunk(a, r) => {
            value_free_vars_into(a, subst, acc);
            value_free_vars_into(r, subst, acc);
        }
        ValueTy::Con(_, _, a) => {
            for x in a {
                value_free_vars_into(x, subst, acc);
            }
        }
        ValueTy::Forall(p) => {
            // A polytype's bound variables are NOT free in it; its body's
            // other free variables are (a nested forall body may mention an
            // outer signature variable).
            let mut inner: Vec<TypeVarId> = Vec::new();
            value_free_vars_into(&p.body, subst, &mut inner);
            for v in inner {
                if !p.vars.iter().any(|(b, _)| *b == v) && !acc.contains(&v) {
                    acc.push(v);
                }
            }
        }
        ValueTy::UnboxedTuple1(a) => value_free_vars_into(a, subst, acc),
        ValueTy::UnboxedTuple2(a, b) => {
            value_free_vars_into(a, subst, acc);
            value_free_vars_into(b, subst, acc);
        }
        ValueTy::UnboxedTuple3(a, b, c) => {
            value_free_vars_into(a, subst, acc);
            value_free_vars_into(b, subst, acc);
            value_free_vars_into(c, subst, acc);
        }
        // A buffer's element carries free variables too.
        _ => {}
    }
}

/// Substitute quantified value-type variables with fresh ids, recursively over
/// `Func`/`Data`/`Newtype`/`App` arguments and `TyConApp` heads. Every
/// `Var(v)`/`TyConVar(v)`/`TyConApp(v, ..)` whose id is in `fresh` is replaced
/// by its fresh counterpart; unquantified vars pass through unchanged.
fn value_instantiate(t: &ValueTy, fresh: &HashMap<TypeVarId, TypeVarId>) -> ValueTy {
    match t {
        ValueTy::Var(v) => fresh
            .get(v)
            .map(|f| ValueTy::Var(*f))
            .unwrap_or_else(|| t.clone()),
        ValueTy::TyConVar(v) => fresh
            .get(v)
            .map(|f| ValueTy::TyConVar(*f))
            .unwrap_or_else(|| t.clone()),
        ValueTy::TyConApp(f, args) => {
            let args = args.iter().map(|a| value_instantiate(a, fresh)).collect();
            let f = fresh.get(f).copied().unwrap_or(*f);
            ValueTy::TyConApp(f, args)
        }
        ValueTy::Thunk(a, r) => {
            ValueTy::thunk(value_instantiate(a, fresh), value_instantiate(r, fresh))
        }
        ValueTy::Con(name, owner, a) => {
            let a = a.iter().map(|x| value_instantiate(x, fresh)).collect();
            ValueTy::Con(name.clone(), *owner, a)
        }
        ValueTy::Forall(p) => {
            // A polytype's own bound ids are NOT scheme-quantified variables:
            // keep them bound (fresh ids for the body's free occurrences of
            // scheme variables only). Constraints over free scheme variables
            // are renamed too.
            let bound: HashSet<TypeVarId> = p.vars.iter().map(|(v, _)| *v).collect();
            let inner_fresh: HashMap<TypeVarId, TypeVarId> = fresh
                .iter()
                .filter(|(k, _)| !bound.contains(k))
                .map(|(k, v)| (*k, *v))
                .collect();
            let body = value_instantiate(&p.body, &inner_fresh);
            let constraints = p
                .constraints
                .iter()
                .map(|(c, v)| (c.clone(), inner_fresh.get(v).copied().unwrap_or(*v)))
                .collect();
            ValueTy::Forall(Box::new(PolyTy {
                vars: p.vars.clone(),
                constraints,
                body,
            }))
        }
        ValueTy::UnboxedTuple1(a) => ValueTy::UnboxedTuple1(Box::new(value_instantiate(a, fresh))),
        ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(value_instantiate(a, fresh)),
            Box::new(value_instantiate(b, fresh)),
        ),
        ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(value_instantiate(a, fresh)),
            Box::new(value_instantiate(b, fresh)),
            Box::new(value_instantiate(c, fresh)),
        ),
        _ => t.clone(),
    }
}

/// Infer one arm's guards (each must be a Bool value) and unify all its bodies
/// into the running result type. The arm's pattern vars must already be bound
/// in `ctx.locals`.
///
/// `expected` is the whole `match`'s expected type, threaded into each arm body
/// exactly as `if` threads it into its branches: an arm body that IS a literal
/// takes its representation from there (`f :: Integer -> Integer; f p = case p
/// of { 2 -> 5; _ -> p }`), instead of defaulting to `Int` and contradicting the
/// declaration.
/// Pin the scrutinee type of a pattern guard from the pattern's constructor.
///
/// A pattern guard `Just y <- e` is a match: `e`'s type must be `Maybe a`, and
/// `y : a`. The ordinary `case` path pins the scrutinee in `infer_match_expr`
/// before binding the pattern; a guard has no such pre-pass, so the pin happens
/// here: the constructor's sum and arity determine the expected type, and the
/// pattern's payload binding (`bind_pattern`) then resolves `y` from it.
fn pin_pattern_scrutinee(
    ctx: &mut Ctx,
    pat: &Pattern,
    vty: &ValueTy,
    span: Span,
) -> Result<(), CompileError> {
    match pat.shape() {
        Pattern::Ctor(name, owner, _) => {
            if let Some(wrapper) = ctx.env.newtype_of_ctor(name) {
                let wrapper = wrapper.to_string();
                let arity = ctx.env.newtype_info(&wrapper).map_or(0, |i| i.arity());
                let args = (0..arity).map(|_| ctx.fresh_vty()).collect();
                let ty = ValueTy::Con(
                    ctx.env.intern(&wrapper),
                    ctx.env.tycon_owner_in(&wrapper, ctx.module),
                    args,
                );
                unify_value(&ctx.env, vty, &ty, &mut ctx.subst, span)?;
                return Ok(());
            }
            let sum_name = match ctx.subst.resolve_value(vty) {
                ValueTy::Con(n, _, _)
                    if ctx
                        .data_of(&n.as_str(&ctx.env))
                        .is_some_and(|i| !i.constructors().is_empty()) =>
                {
                    n.as_str(&ctx.env)
                }
                _ => match sum_types_with_ctor(ctx, name).first() {
                    Some((n, _)) => n.clone(),
                    None => return Ok(()),
                },
            };
            let resolved = ctx.subst.resolve_value(vty);
            let scrutinee_args: Vec<ValueTy> = match &resolved {
                ValueTy::Con(_, _, a) => a.clone(),
                _ => vec![],
            };
            let arity = scrutinee_args.len().max(
                ctx.env
                    .ctor_sum_arity_at(name, *owner)
                    .or_else(|| ctx.env.type_ctor_arity_in(&sum_name, ctx.module))
                    .unwrap_or(0),
            );
            let mut args = scrutinee_args;
            while args.len() < arity {
                args.push(ctx.fresh_vty());
            }
            let ty = ValueTy::Con(
                ctx.env.intern(&sum_name),
                ctx.env.tycon_owner_in(&sum_name, ctx.module),
                args,
            );
            unify_value(&ctx.env, vty, &ty, &mut ctx.subst, span)?;
            Ok(())
        }
        Pattern::Record(ctor, owner, _) => {
            // A record pattern's constructor: resolve its type and pin.
            let ty_name = ctx
                .env
                .type_of_ctor(ctor, ctx.module)
                .unwrap_or_else(|| ctor.to_string());
            let arity = ctx
                .env
                .type_ctor_arity_in(&ty_name, ctx.module)
                .unwrap_or(0);
            let args = (0..arity).map(|_| ctx.fresh_vty()).collect();
            let ty = ValueTy::Con(
                ctx.env.intern(&ty_name),
                ctx.env.tycon_owner_in(&ty_name, ctx.module),
                args,
            );
            let _ = owner;
            unify_value(&ctx.env, vty, &ty, &mut ctx.subst, span)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn infer_guarded_arm_body(
    ctx: &mut Ctx,
    arm: &MatchArm,
    result: &mut Option<ValueTy>,
    expected: Option<ValueTy>,
) -> Result<(), CompileError> {
    for (gs, body) in &arm.guards {
        // Each alternative's guard sequence is checked in a scope that starts
        // at the arm's pattern bindings (already in ctx.locals) and grows with
        // the bindings each guard introduces (Haskell 2010 §3.13: bindings
        // introduced by a guard are in scope in the following guards and the
        // body). The whole sequence has one result, so the added bindings are
        // only visible inside this alternative.
        let saved = ctx.locals.clone();
        let mut pushed = 0usize;
        for g in gs {
            match g {
                crate::ast::Guard::Bool(e) => {
                    let gt = infer_expr(ctx, e)?;
                    if gt.arity_out() != 1
                        || !matches!(ctx.subst.resolve_value(&gt.vty), t if t == ValueTy::bool_ty(&ctx.env))
                    {
                        return Err(CompileError::Type {
                            msg: "match guard must be a Bool value".into(),
                            span: e.span(),
                        });
                    }
                }
                crate::ast::Guard::Pat(pat, e) => {
                    let et = infer_expr(ctx, e)?;
                    if et.arity_out() != 1 {
                        return Err(CompileError::Type {
                            msg: "pattern guard expression must be a value".into(),
                            span: e.span(),
                        });
                    }
                    pin_pattern_scrutinee(ctx, pat, &et.vty, e.span())?;
                    bind_pattern(ctx, pat, &et.vty, "", e.span())?;
                }
                crate::ast::Guard::Let(ds) => {
                    ctx.push_scope();
                    pushed += 1;
                    infer_decl_group_scoped(ctx, ds, false)?;
                }
            }
        }
        let bt = infer_expr_expected(ctx, body, expected.clone())?;
        let bv = arm_result_vty(&ctx.env, bt, body, body.span())?;
        for _ in 0..pushed {
            ctx.pop_scope();
        }
        ctx.locals = saved;
        if let Some(acc) = result {
            unify_value(&ctx.env, acc, &bv, &mut ctx.subst, body.span())?;
        } else {
            *result = Some(bv);
        }
    }
    Ok(())
}

/// An arm is "guarded" if it has more than one alternative or its first
/// alternative carries a guard sequence (the bare `-> body` form has none).
fn arm_is_guarded(arm: &MatchArm) -> bool {
    arm.guards.len() > 1 || !matches!(arm.guards.first(), Some((gs, _)) if gs.is_empty())
}

/// Whether an arm's guard alternatives END in an unconditional fallback — a
/// literal `True` guard or the Prelude constant `otherwise`.
///
/// Such an arm covers its pattern completely: at runtime the preceding guards
/// either match or fall through into the final `True` alternative. Haskell 2010
/// gives `otherwise` no special status in the totality rule (§4.4.3.1): the
/// compiler recognises the fallback because the Prelude binds
/// `otherwise = True`. GHC's coverage checker does the same (its
/// always-true-guard test looks for the literal `True` and the name
/// `otherwise`), and so does this one — `otherwise` otherwise behaves as the
/// ordinary Bool value it is.
fn arm_ends_unconditionally(arm: &MatchArm) -> bool {
    match arm.guards.last() {
        // A written alternative with NO guard is the bare `pattern -> body`
        // form, which always matches.
        Some((gs, _)) if gs.is_empty() => true,
        Some((gs, _)) => gs.iter().all(guard_is_always_true),
        None => false,
    }
}

/// Whether a guard is unconditionally true by construction: the literal `True`,
/// the Prelude constant `otherwise`, or a `let` guard (which always succeeds).
fn guard_is_always_true(guard: &crate::ast::Guard) -> bool {
    match guard {
        // The Report spells the constructor `True`; the lowercase spelling is
        // an alias the parser resolves to the same reference.
        crate::ast::Guard::Bool(Expr::Ref(name, _, _)) => name == "True" || name == "otherwise",
        crate::ast::Guard::Bool(Expr::Ctor { ctor, fields, .. }) => {
            ctor == "True" && fields.is_empty()
        }
        crate::ast::Guard::Let(_) => true,
        _ => false,
    }
}

/// Bind a pattern's variables into `ctx.locals` and type-check the pattern
/// against `vty` (recursively for nested constructor patterns).
///
/// The sum context is derived from the VALUE TYPE being matched at each
/// recursion level, so a nested constructor pattern (`Just (Left x)`) looks up
/// `Left` in `Either` (the payload's sum), not `Maybe`. `fallback_sum` is used
/// only when the matched type is not yet a known sum (a top-level wire
/// scrutinee still typed by a fresh var).
/// Haskell 2010 §3.17: a pattern is LINEAR — no variable may be bound twice
/// in the same pattern (`f (x, x) = …`, `f x@x = …`, `~(x, x)`). The Report
/// makes this a static condition ("A pattern is said to be linear if it has no
/// repeated variable; it is a static error if a pattern in a binding group is
/// not linear").
fn check_pattern_linear(pattern: &Pattern, span: Span) -> Result<(), CompileError> {
    fn walk(p: &Pattern, seen: &mut Vec<String>, span: Span) -> Result<(), CompileError> {
        match p {
            Pattern::Var(n) => {
                if seen.iter().any(|s| s == n) {
                    return Err(CompileError::Type {
                        msg: format!(
                            "conflicting definitions for `{n}`: the pattern is not linear"
                        ),
                        span,
                    });
                }
                seen.push(n.clone());
                Ok(())
            }
            Pattern::Wild | Pattern::NumericLit(_) | Pattern::CharLit(_) | Pattern::StrLit(_) => {
                Ok(())
            }
            Pattern::Ctor(_, _, args) => {
                for a in args {
                    walk(a, seen, span)?;
                }
                Ok(())
            }
            Pattern::Record(_, _, fields) => {
                for (_, a) in fields {
                    walk(a, seen, span)?;
                }
                Ok(())
            }
            Pattern::As(name, inner) => {
                walk(&Pattern::Var(name.clone()), seen, span)?;
                walk(inner, seen, span)
            }
            Pattern::Irrefutable(inner) | Pattern::Bang(inner) => walk(inner, seen, span),
            Pattern::UnboxedTuple1(a) => walk(a, seen, span),
            Pattern::UnboxedTuple2(a, b) => {
                walk(a, seen, span)?;
                walk(b, seen, span)
            }
            Pattern::UnboxedTuple3(a, b, c) => {
                walk(a, seen, span)?;
                walk(b, seen, span)?;
                walk(c, seen, span)
            }
        }
    }
    let mut seen = Vec::new();
    walk(pattern, &mut seen, span)
}

fn bind_pattern(
    ctx: &mut Ctx,
    pattern: &Pattern,
    vty: &ValueTy,
    fallback_sum: &str,
    arm_span: Span,
) -> Result<(), CompileError> {
    check_pattern_linear(pattern, arm_span)?;
    bind_pattern_inner(ctx, pattern, vty, fallback_sum, arm_span)
}

fn bind_pattern_inner(
    ctx: &mut Ctx,
    pattern: &Pattern,
    vty: &ValueTy,
    fallback_sum: &str,
    arm_span: Span,
) -> Result<(), CompileError> {
    match pattern {
        Pattern::Var(name) => {
            ctx.locals
                .insert(name.clone(), ArrowTy::value_channel(vty.clone()));
            Ok(())
        }
        Pattern::Wild => Ok(()),
        Pattern::Record(ctor, _, fields) => {
            // Resolve the record pattern against the declaration: each written
            // field must exist on the constructor and be checked at its
            // declared field type. Desugares to matching the named fields in
            // written order.
            let ty_name = ctx
                .env
                .type_of_ctor(ctor, ctx.module)
                .unwrap_or_else(|| ctor.to_string());
            let cs = ctx
                .env
                .data_of_owned(&ty_name, ctx.module)
                .and_then(|i| i.constructor(ctor))
                .map(|c| c.fields.clone());
            let Some(ctor_fields) = cs else {
                return Err(CompileError::Type {
                    msg: format!("`{ctor}` is not a constructor, so it has no fields"),
                    span: arm_span,
                });
            };
            for (fname, pat) in fields {
                let Some(fi) = ctor_fields
                    .iter()
                    .position(|f| f.name.as_deref() == Some(fname.as_str()))
                else {
                    return Err(CompileError::Type {
                        msg: format!("no field `{fname}` in `{ctor}`"),
                        span: arm_span,
                    });
                };
                let fty = &ctor_fields[fi].ty;
                bind_pattern_inner(ctx, pat, fty, fallback_sum, arm_span)?;
            }
            Ok(())
        }
        Pattern::As(name, inner) => {
            ctx.locals
                .insert(name.clone(), ArrowTy::value_channel(vty.clone()));
            bind_pattern_inner(ctx, inner, vty, fallback_sum, arm_span)
        }
        Pattern::Irrefutable(inner) => bind_pattern_inner(ctx, inner, vty, fallback_sum, arm_span),
        Pattern::Ctor(name, owner, args) => {
            // A NEWTYPE constructor is not a sum constructor: `newtype N = P`
            // has exactly one constructor, so matching it is an unconditional
            // UNWRAP, not a tag comparison. Resolving it through
            // `sum_types_with_ctor` (which scans declared data shapes) made
            // `case w of { N q -> … }` report `unknown constructor`, while the
            // SAME constructor worked in expression position (`N x`), where the
            // resolver consults `newtypes`. One constructor, one question — ask
            // `newtypes` here too.
            if let Some(wrapper) = ctx.env.newtype_of_ctor(name) {
                let wrapper = wrapper.to_string();
                let name = &wrapper;
                if args.len() != 1 {
                    return Err(CompileError::Type {
                        msg: format!(
                            "newtype constructor `{name}` expects 1 pattern, got {}",
                            args.len()
                        ),
                        span: arm_span,
                    });
                }
                // The payload's type is the wrapper's declared FIELD, with the
                // wrapper's parameters bound to the SCRUTINEE's arguments.
                // Passing `&[]` left every parameter a placeholder, so
                // `case m of { STM f -> f s }` bound `f` to a function whose
                // parameter type was an unsubstituted variable — the body then
                // reported "unknown identifier".
                let scrutinee_args: Vec<ValueTy> = match ctx.subst.resolve_value(vty) {
                    ValueTy::Con(_, _, a) => a,
                    _ => Vec::new(),
                };
                let field_ty = ctx
                    .env
                    .newtype_field_vty(name, &scrutinee_args)
                    .unwrap_or(ValueTy::double_ty(&ctx.env));
                let field_name = ctx
                    .env
                    .newtype_info(name)
                    .map(|i| i.target_spelling())
                    .unwrap_or_default();
                let inner = field_ty;
                bind_pattern_inner(ctx, &args[0], &inner, &field_name, arm_span)?;
                return Ok(());
            }
            // The sum this constructor belongs to: the type being matched when
            // it is itself a sum, else the caller's fallback (top-level wire
            // scrutinees whose type is still a fresh var).
            let resolved = ctx.subst.resolve_value(vty);

            let sum_name = match &resolved {
                // ANY declared type can be pattern-matched, including a
                // product: its single constructor is a constructor like any
                // other (`Void`'s field, `Tuple2`'s `first`/`second`). Requiring
                // more than one constructor made a product's constructor
                // unknown to the matcher.
                ValueTy::Con(n, _, _)
                    if ctx
                        .data_of(&n.as_str(&ctx.env))
                        .is_some_and(|i| !i.constructors().is_empty()) =>
                {
                    n.as_str(&ctx.env)
                }
                // AN OPEN SCRUTINEE IS PINNED BY ITS CONSTRUCTOR.
                //
                // A nested pattern arrives here with an unresolved component
                // (`case v of { (Just (x, y)) -> x }` leaves `Just`'s payload a
                // variable), and §3.17's next match is what DECIDES that
                // component's type: the constructor names the sum. Falling back
                // to the ENCLOSING sum asked `Maybe` for `(,)` and reported
                // ``unknown constructor `(,)` for `Maybe` `` — MEASURED, and the
                // same defect refused `case (xs, ys) of { ([], []) -> … }` with
                // ``unknown constructor `[]` for `Tuple2` ``.
                //
                // The fallback is therefore consulted ONLY when the constructor
                // itself names no visible sum (an abstract or misspelled one),
                // so its diagnostic still points at the level the user wrote.
                _ => {
                    let found = sum_types_with_ctor(ctx, name);
                    match found.first() {
                        Some((n, _)) => n.clone(),
                        None => fallback_sum.to_string(),
                    }
                }
            };
            // THE CONSTRUCTOR'S OWN DECLARATION, not the spelling's scope.
            //
            // `type_ctor_arity(&sum_name)` asks `ctx.module` — whoever is typing —
            // which MEASURED `data Tuple2 = MyPair Double` answering arity 0 for
            // the Prelude's own `case p of { (st, a) -> … }`, because the
            // program's module is the reader. The pattern node CARRIES its owner
            // since a constructor denotes an entity (§5.5.2), so the declaration
            // is the one in THAT module.
            let is_builtin = match ctx.env.ctor_sum_arity_at(name, *owner) {
                Some(_) => true,
                None => ctx.m().type_ctor_arity(&sum_name).is_some(),
            };
            let scrutinee_args: Vec<ValueTy> = match &resolved {
                ValueTy::Con(_, _, a) => a.clone(),
                _ => vec![],
            };
            let payload = match sum_ctor_payload(ctx, &sum_name, name) {
                Some(p) => p,
                None => {
                    return Err(CompileError::Type {
                        msg: format!("unknown constructor `{name}` for `{sum_name}`"),
                        span: arm_span,
                    });
                }
            };
            if args.len() != payload.len() {
                return Err(CompileError::Type {
                    msg: format!("wrong number of patterns for constructor `{name}`"),
                    span: arm_span,
                });
            }
            // A builtin payload entry is a PARAMETER POSITION (`Var(1)` is the
            // first parameter), and `scrutinee_args[k-1]` is what that parameter
            // IS at this match site — for `case b of ((lo1,lo2),(hi1,hi2))`
            // against `b :: Tuple2 (Tuple2 a b) (Tuple2 a b)`, the OUTER tuple's
            // parameters are the two inner `Tuple2 a b`s, so `lo1 :: Tuple2 a b`
            // and `hi1 :: Tuple2 a b` — the same type, as GHC requires.
            //
            // MEASURED on GHC 9.10.3 (`-XHaskell2010`), for
            // `((Int,Char),(Int,Char))`: `(lo1 :: Int, lo2 :: Char)` and
            // `(hi1 :: Int, hi2 :: Char)` both typecheck, while
            // `(lo1 :: Int, hi1 :: Char)` is rejected — so the split is
            // `lo1,hi1 :: a` and `lo2,hi2 :: b`, i.e. each AXIS keeps one pair.
            //
            // MEASURED in rill (`index ((0,2),(1,3)) (1,2)`): the payloads are
            // read from `scrutinee_args` correctly at every level, but the
            // instance head binding arrives with the CONTAINER'ы components
            // (`a := Var(8)`) instead of the head's own parameters, so the
            // nested `index ((lo1,hi1)) i1` is dispatched at
            // `Ix (Tuple2 Var8 Var12)` while the given stack holds
            // `Ix (Tuple2 V7 V8)` — no witness matches, the SAME instance is
            // re-selected, and the process dies of a stack overflow.
            for (arg, pt) in args.iter().zip(payload.iter()) {
                // BUILTIN PAYLOADS CARRY PLACEHOLDER TYPE PARAMS, and they must
                // be substituted DEEPLY.
                //
                // A `data` shape's fields spell their parameters as `Var(k)`
                // placeholders in the same numeric space as live inference
                // variables (`data [a] = [] | a : [a]` gives the `:` payload
                // `[Var(1), Con(List, [Var(1)])]`). Substituting only the field's
                // OUTER form left the NESTED occurrence untouched: the tail of a
                // `(a1:a2)` pattern kept `Con(List, [Var(1)])` instead of the
                // scrutinee's element, so the recursive `a2 == q2` inside
                // `Eq []`'s body compared `[Var(1)]` — a type nothing had
                // constrained — and `record_selection` recorded `Eq [()]` once
                // that stray variable defaulted. MEASURED: that phantom
                // dictionary sorted ahead of the real `Eq [Double]` in the plan
                // and `[1.0] == [1.0]` took it, matching nothing at run time.
                //
                // `substitute_field_params` is the deep version, and the same
                // one the constructor-scheme path uses, so a field's type is read
                // one way everywhere.
                let raw_pt = if is_builtin {
                    substitute_field_params(pt, &scrutinee_args)
                } else {
                    pt.clone()
                };
                let resolved_pt = ctx.subst.resolve_value(&raw_pt);
                // THE COMPONENT'S OWN TYPE IS THE FALLBACK, not this level's sum.
                //
                // A nested pattern is a match against the COMPONENT
                // (Haskell 2010 §3.17 desugars `C (p1, p2)` into a match on `C`'s
                // payload, then a match on that payload's pattern), so the inner
                // constructor must be looked up in the COMPONENT's sum. Passing
                // this level's `sum_name` made `case v of { (Just (x, y)) -> x }`
                // report ``unknown constructor `(,)` for `Maybe` `` and
                // `case (xs, ys) of { ([], []) -> … }` report
                // ``unknown constructor `[]` for `Tuple2` `` — MEASURED, and the
                // two are one defect.
                //
                // `bind_pattern` ALREADY prefers a resolved `Con` scrutinee over
                // its fallback, so the fallback only matters when the component's
                // type is still open; naming the component (or nothing) is then
                // the honest answer, and the nested level resolves it once the
                // unification above has settled it.
                let inner_fallback = match &resolved_pt {
                    ValueTy::Con(n, _, _) => n.as_str(&ctx.env),
                    // AN OPEN COMPONENT IS NOT THIS LEVEL'S SUM. `case v of
                    // { (Just (x, y)) -> x }` leaves `Just`'s payload open
                    // (`Var(3)`), and the inner `(,)` PINS it — that is what a
                    // nested pattern does (§3.17 matches the component next, and
                    // the component's type is whatever the inner pattern says).
                    // Naming the outer sum here made the inner constructor be
                    // looked up in `Maybe`, which reported
                    // ``unknown constructor `(,)` for `Maybe` ``; an empty
                    // fallback lets `bind_pattern`'s own `Con`-from-constructor
                    // resolution do that pinning.
                    _ => String::new(),
                };
                bind_pattern_inner(ctx, arg, &resolved_pt, &inner_fallback, arm_span)?;
            }
            Ok(())
        }
        Pattern::NumericLit(nl) => {
            // A literal pattern at the scrutinee's (component's) type. The
            // static class constraint comes from the literal kind (Haskell 2010
            // §3.17.2): an integer literal needs `Num`, a fractional one
            // `Fractional`, and the `(==)` test needs `Eq`; the type itself is
            // the scrutinee's, never a fixed representation chosen here.
            let (class, fallback) = match nl {
                crate::ast::NumericLit::Integer(_) => ("Num", ValueTy::int_ty(&ctx.env)),
                crate::ast::NumericLit::Fractional(..) => {
                    ("Fractional", ValueTy::double_ty(&ctx.env))
                }
            };
            let resolved = ctx.subst.resolve_value(vty);
            if resolved == fallback
                || ctx.env.is_int_ty(&resolved)
                || ctx.env.is_double_ty(&resolved)
                || ctx.env.is_integer_ty(&resolved)
            {
                Ok(())
            } else {
                unify_value(&ctx.env, vty, &fallback, &mut ctx.subst, arm_span)
            }
            .map_err(|e| {
                let _ = class;
                e
            })
        }
        Pattern::CharLit(_) => unify_value(
            &ctx.env,
            vty,
            &ValueTy::builtin_ty(&ctx.env, "Char", Vec::new()),
            &mut ctx.subst,
            arm_span,
        ),
        Pattern::StrLit(_) => unify_value(
            &ctx.env,
            vty,
            &ValueTy::string_ty(&ctx.env),
            &mut ctx.subst,
            arm_span,
        ),
        // A bang pattern forces the matched value at runtime but does not change
        // its type: bind/check the inner pattern.
        Pattern::Bang(inner) => bind_pattern_inner(ctx, inner, vty, fallback_sum, arm_span),
        // An unboxed tuple pattern is compiler-only; the scrutinee must BE an
        // unboxed tuple of the same arity, so unify against that shape and bind
        // each component against its resolved type. A mismatch is a type error,
        // never a silent `Ok(())`.
        Pattern::UnboxedTuple1(a) => {
            let x = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                vty,
                &ValueTy::UnboxedTuple1(Box::new(x.clone())),
                &mut ctx.subst,
                arm_span,
            )?;
            let x = ctx.subst.resolve_value(&x);
            bind_pattern_inner(ctx, a, &x, fallback_sum, arm_span)
        }
        Pattern::UnboxedTuple2(a, b) => {
            let x = ctx.fresh_vty();
            let y = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                vty,
                &ValueTy::UnboxedTuple2(Box::new(x.clone()), Box::new(y.clone())),
                &mut ctx.subst,
                arm_span,
            )?;
            let x = ctx.subst.resolve_value(&x);
            let y = ctx.subst.resolve_value(&y);
            bind_pattern_inner(ctx, a, &x, fallback_sum, arm_span)?;
            bind_pattern_inner(ctx, b, &y, fallback_sum, arm_span)
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            let x = ctx.fresh_vty();
            let y = ctx.fresh_vty();
            let z = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                vty,
                &ValueTy::UnboxedTuple3(
                    Box::new(x.clone()),
                    Box::new(y.clone()),
                    Box::new(z.clone()),
                ),
                &mut ctx.subst,
                arm_span,
            )?;
            let x = ctx.subst.resolve_value(&x);
            let y = ctx.subst.resolve_value(&y);
            let z = ctx.subst.resolve_value(&z);
            bind_pattern_inner(ctx, a, &x, fallback_sum, arm_span)?;
            bind_pattern_inner(ctx, b, &y, fallback_sum, arm_span)?;
            bind_pattern_inner(ctx, c, &z, fallback_sum, arm_span)
        }
    }
}

/// Type-check every arm against the (already pinned) sum scrutinee: patterns,
/// guards (Bool), and unified bodies. The pattern is bound into `ctx.locals`
/// BEFORE the guards and bodies are inferred, because a guard references the
/// pattern's bound variables (`n | n > 0 => ...` needs `n`). Returns the
/// unified arm-body result value type.
fn check_match_arms(
    ctx: &mut Ctx,
    sum_name: &str,
    scrutinee_vty: &ValueTy,
    arms: &[MatchArm],
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ValueTy, CompileError> {
    let mut result: Option<ValueTy> = None;
    for arm in arms {
        let saved = ctx.locals.clone();
        bind_pattern(ctx, &arm.pattern, scrutinee_vty, sum_name, arm.span)?;
        infer_guarded_arm_body(ctx, arm, &mut result, expected.clone())?;
        ctx.locals = saved;
    }
    check_exhaustive_sum(ctx, sum_name, arms, span)?;
    Ok(result.unwrap_or_else(|| ValueTy::double_ty(&ctx.env)))
}

/// Pin a literal pattern's type to the scrutinee type (so a `Wire` scrutinee
/// infers `Int` from a `0` arm) and bind variable patterns.
fn check_scalar_pattern(
    ctx: &mut Ctx,
    pattern: &Pattern,
    scrutinee_vty: &ValueTy,
    arm_span: Span,
) -> Result<(), CompileError> {
    check_pattern_linear(pattern, arm_span)?;
    check_scalar_pattern_inner(ctx, pattern, scrutinee_vty, arm_span)
}

fn check_scalar_pattern_inner(
    ctx: &mut Ctx,
    pattern: &Pattern,
    scrutinee_vty: &ValueTy,
    arm_span: Span,
) -> Result<(), CompileError> {
    match pattern {
        Pattern::Var(name) => {
            ctx.locals
                .insert(name.clone(), ArrowTy::value_channel(scrutinee_vty.clone()));
            Ok(())
        }
        Pattern::Wild => Ok(()),
        Pattern::Record(ctor, _, fields) => {
            let ty_name = ctx
                .env
                .type_of_ctor(ctor, ctx.module)
                .unwrap_or_else(|| ctor.to_string());
            let cs = ctx
                .env
                .data_of_owned(&ty_name, ctx.module)
                .and_then(|i| i.constructor(ctor))
                .map(|c| c.fields.clone());
            let Some(ctor_fields) = cs else {
                return Err(CompileError::Type {
                    msg: format!("`{ctor}` is not a constructor, so it has no fields"),
                    span: arm_span,
                });
            };
            for (fname, pat) in fields {
                let Some(fi) = ctor_fields
                    .iter()
                    .position(|f| f.name.as_deref() == Some(fname.as_str()))
                else {
                    return Err(CompileError::Type {
                        msg: format!("no field `{fname}` in `{ctor}`"),
                        span: arm_span,
                    });
                };
                let fty = &ctor_fields[fi].ty;
                check_scalar_pattern_inner(ctx, pat, fty, arm_span)?;
            }
            Ok(())
        }
        Pattern::As(name, inner) => {
            ctx.locals
                .insert(name.clone(), ArrowTy::value_channel(scrutinee_vty.clone()));
            check_scalar_pattern_inner(ctx, inner, scrutinee_vty, arm_span)
        }
        Pattern::Irrefutable(inner) => {
            check_scalar_pattern_inner(ctx, inner, scrutinee_vty, arm_span)
        }
        Pattern::NumericLit(nl) => {
            let fallback = match nl {
                crate::ast::NumericLit::Integer(_) => ValueTy::int_ty(&ctx.env),
                crate::ast::NumericLit::Fractional(..) => ValueTy::double_ty(&ctx.env),
            };
            let resolved = ctx.subst.resolve_value(scrutinee_vty);
            if resolved == fallback
                || ctx.env.is_int_ty(&resolved)
                || ctx.env.is_double_ty(&resolved)
                || ctx.env.is_integer_ty(&resolved)
            {
                Ok(())
            } else {
                unify_value(&ctx.env, scrutinee_vty, &fallback, &mut ctx.subst, arm_span)
            }
        }
        Pattern::CharLit(_) => unify_value(
            &ctx.env,
            scrutinee_vty,
            &ValueTy::builtin_ty(&ctx.env, "Char", Vec::new()),
            &mut ctx.subst,
            arm_span,
        ),
        Pattern::StrLit(_) => unify_value(
            &ctx.env,
            scrutinee_vty,
            &ValueTy::string_ty(&ctx.env),
            &mut ctx.subst,
            arm_span,
        ),
        Pattern::Ctor(_, _, _) => Err(CompileError::Type {
            msg: "constructor pattern requires a sum scrutinee".into(),
            span: arm_span,
        }),
        Pattern::Bang(inner) => check_scalar_pattern_inner(ctx, inner, scrutinee_vty, arm_span),
        // Unboxed tuple patterns: the scrutinee must be an unboxed tuple of
        // the same arity; unify to enforce that and check each component.
        Pattern::UnboxedTuple1(a) => {
            let x = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                scrutinee_vty,
                &ValueTy::UnboxedTuple1(Box::new(x.clone())),
                &mut ctx.subst,
                arm_span,
            )?;
            let x = ctx.subst.resolve_value(&x);
            check_scalar_pattern_inner(ctx, a, &x, arm_span)
        }
        Pattern::UnboxedTuple2(a, b) => {
            let x = ctx.fresh_vty();
            let y = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                scrutinee_vty,
                &ValueTy::UnboxedTuple2(Box::new(x.clone()), Box::new(y.clone())),
                &mut ctx.subst,
                arm_span,
            )?;
            let x = ctx.subst.resolve_value(&x);
            let y = ctx.subst.resolve_value(&y);
            check_scalar_pattern_inner(ctx, a, &x, arm_span)?;
            check_scalar_pattern_inner(ctx, b, &y, arm_span)
        }
        Pattern::UnboxedTuple3(a, b, c) => {
            let x = ctx.fresh_vty();
            let y = ctx.fresh_vty();
            let z = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                scrutinee_vty,
                &ValueTy::UnboxedTuple3(
                    Box::new(x.clone()),
                    Box::new(y.clone()),
                    Box::new(z.clone()),
                ),
                &mut ctx.subst,
                arm_span,
            )?;
            let x = ctx.subst.resolve_value(&x);
            let y = ctx.subst.resolve_value(&y);
            let z = ctx.subst.resolve_value(&z);
            check_scalar_pattern_inner(ctx, a, &x, arm_span)?;
            check_scalar_pattern_inner(ctx, b, &y, arm_span)?;
            check_scalar_pattern_inner(ctx, c, &z, arm_span)
        }
    }
}

/// Scalar totality: the match needs a `Wild`/`Var` arm.
///
/// A boolean match is NOT a scalar match: `Bool` is an ordinary sum type, so a
/// `case b of { False -> …; True -> … }` is checked against the sum's
/// constructor set by [`check_exhaustive_sum`], exactly like `Maybe`.
fn check_exhaustive_scalar(
    ctx: &Ctx,
    arms: &[MatchArm],
    _scrutinee_vty: &ValueTy,
    span: Span,
) -> Result<(), CompileError> {
    let has_wild = arms.iter().any(|a| {
        (!arm_is_guarded(a) || arm_ends_unconditionally(a))
            && matches!(a.pattern.shape(), Pattern::Wild | Pattern::Var(_))
    });
    if has_wild || totality_is_dynamic(ctx.mode) {
        return Ok(());
    }
    // An unboxed tuple has exactly one constructor shape, so an arm whose
    // pattern is `(# p1, …, pn #)` with every `pi` itself irrefutable covers
    // every value of the tuple type.
    let has_total_tuple = arms.iter().any(|a| {
        (!arm_is_guarded(a) || arm_ends_unconditionally(a))
            && match a.pattern.shape() {
                Pattern::UnboxedTuple1(a) => pattern_is_irrefutable(a),
                Pattern::UnboxedTuple2(a, b) => {
                    pattern_is_irrefutable(a) && pattern_is_irrefutable(b)
                }
                Pattern::UnboxedTuple3(a, b, c) => {
                    pattern_is_irrefutable(a)
                        && pattern_is_irrefutable(b)
                        && pattern_is_irrefutable(c)
                }
                _ => false,
            }
    });
    if has_total_tuple || totality_is_dynamic(ctx.mode) {
        return Ok(());
    }
    Err(CompileError::Type {
        msg: "non-exhaustive match: a scalar match needs a `_` (or variable) arm".into(),
        span,
    })
}

/// Whether a pattern matches every value of its type (wildcard, variable, or
/// an unboxed tuple of irrefutable components).
fn pattern_is_irrefutable(p: &Pattern) -> bool {
    match p.shape() {
        Pattern::Wild | Pattern::Var(_) => true,
        Pattern::UnboxedTuple1(a) => pattern_is_irrefutable(a),
        Pattern::UnboxedTuple2(a, b) => pattern_is_irrefutable(a) && pattern_is_irrefutable(b),
        Pattern::UnboxedTuple3(a, b, c) => {
            pattern_is_irrefutable(a) && pattern_is_irrefutable(b) && pattern_is_irrefutable(c)
        }
        _ => false,
    }
}

/// Whether a match that no arm covers is a DEFINED result rather than a defect.
///
/// Haskell 2010 §3.13 states the answer outright: «If no alternative succeeds,
/// then the result is ⊥», and §3.3 says the same for a lambda's pattern (§3.17.2
/// lists FAIL as one of matching's three outcomes). So in the Report a partial
/// match is well formed and its uncovered case DIVERGES — GHC 9.10.3 compiles
/// the same program under `-XHaskell2010` and only mentions it under `-Wall`
/// (`-Wincomplete-patterns`, a warning).
///
/// `Mode::Complete` is Haskell 2010 proper (see its own doc), so it takes the
/// Report's reading. `Mode::Realtime` is the opt-in hard-real-time restriction
/// where a thread must never reach ⊥, and there the compile error is the
/// guarantee a program asked for — so it stays.
fn totality_is_dynamic(mode: crate::mode::Mode) -> bool {
    matches!(mode, crate::mode::Mode::Complete)
}

/// Compile-time totality for sums: every constructor is covered by an
/// unguarded arm, or an unguarded Wild/Var arm exists.
fn check_exhaustive_sum(
    ctx: &Ctx,
    sum_name: &str,
    arms: &[MatchArm],
    span: Span,
) -> Result<(), CompileError> {
    // The constructors of the declaration that OWNS them, found through the
    // visible modules (recursively) — never through `data_of`, which answers the
    // declaration the reader's scope selects. With `data Tuple2 = MyPair Double`
    // in the program the two differ, and the check then demanded `MyPair` for a
    // `case` that binds a PAIR (`do`'s desugaring), reporting a match over the
    // prelude's `(,)` as non-exhaustive.
    // The declaration that OWNS the constructors this match mentions: a
    // constructor and its sum are ONE entity, so the arms say which `Tuple2`
    // they belong to when the name is shadowed.
    let mentioned: Vec<&str> = arms
        .iter()
        .filter_map(|a| match a.pattern.shape() {
            Pattern::Ctor(n, _, _) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    let ctors: Vec<String> = match ctx
        .env
        .data_entries_from_module(ctx.module)
        .into_iter()
        .filter(|(n, _, _)| n == sum_name)
        .find(|(_, info, _)| {
            info.constructors()
                .iter()
                .any(|c| mentioned.contains(&c.name.as_str()))
        })
        .map(|(_, info, _)| info)
    {
        Some(info) => info.constructors().iter().map(|c| c.name.clone()).collect(),
        // No arm names a constructor of this sum (an all-wildcard match): there
        // is nothing to check against a particular declaration.
        _ => return Ok(()),
    };
    let mut covered: HashSet<&str> = HashSet::new();
    let mut has_wild = false;
    for a in arms {
        if arm_is_guarded(a) && !arm_ends_unconditionally(a) {
            continue;
        }
        match a.pattern.shape() {
            Pattern::Ctor(name, _, _) => {
                covered.insert(name.as_str());
            }
            Pattern::Wild | Pattern::Var(_) => has_wild = true,
            _ => {}
        }
    }
    if has_wild {
        return Ok(());
    }
    let missing: Vec<String> = ctors
        .into_iter()
        .filter(|c| !covered.contains(c.as_str()))
        .collect();
    // An uncovered constructor DIVERGES in Haskell 2010 (§3.13) rather than
    // making the program ill formed; only the mode that forbids ⊥ keeps this a
    // refusal. See [`totality_is_dynamic`].
    if missing.is_empty() || totality_is_dynamic(ctx.mode) {
        return Ok(());
    }
    Err(CompileError::Type {
        msg: format!(
            "non-exhaustive match: missing constructor(s) {}",
            missing.join(", ")
        ),
        span,
    })
}

/// Infer the diagram type of an expression, synthesizing concrete arities.
/// Convert an EXPRESSION annotation type (`e :: T`, Haskell 2010 §3.12) into a
/// value type.
///
/// The conversion is exactly the one a definition signature gets
/// ([`decl_sig_tys_conv`]): a declared type name resolves through the env, a
/// lowercase name is a fresh type VARIABLE shared by every occurrence of that
/// name in the annotation. Sharing the conversion is what makes `(e :: T)`
/// and `f :: T; f = e` equivalent, which is Haskell 2010's rule.
///
/// [`type_expr_to_vty`] is deliberately NOT used here: it maps an undeclared
/// name to a nominal `Data`, which is right for a builtin signature's concrete
/// types but wrong for an annotation — `e :: a` mentions a type variable, not
/// a type `a`.
fn annot_type_vty(ctx: &mut Ctx, te: &crate::ast::TypeExpr) -> ValueTy {
    let module = ctx.module;
    let env = &ctx.env;
    let mut vars: HashMap<String, ValueTy> = HashMap::new();
    // No class variable is special in an expression annotation: a context's
    // variables are ordinary type variables until a call site solves them.
    let subst = ClassVarSubst::Ctor(String::new(), Vec::new());
    let mut fresh = || ValueTy::Var(ctx.bump());
    conv(env, module, "", &subst, &mut vars, &mut fresh, te)
}

fn infer_expr(ctx: &mut Ctx, e: &Expr) -> Result<ArrowTy, CompileError> {
    infer_expr_expected(ctx, e, None)
}

/// Infer a NUMERIC LITERAL — **stage 1** of the three stages, and the whole of
/// it.
///
/// Haskell 2010 §6.4.1 makes the spelling of a literal an APPLICATION:
///
/// ```text
/// 42    means  fromInteger  (42  :: Integer)  at  Num a        => a
/// 3.14  means  fromRational (a   :: Rational) at  Fractional a => a
/// ```
///
/// so a literal has NO type of its own. What it has is the RESULT VARIABLE of
/// that application, plus the class constraint its method belongs to. This
/// function therefore does exactly three things and decides nothing:
///
/// 1. allocate the result variable;
/// 2. unify it with the expected type, when the position supplies one — the
///    strongest form of the unification evidence the Report's rule reads;
/// 3. record the constraint (`Num a` / `Fractional a`) in the residual store,
///    where stage 2 discharges it against an instance and stage 3 defaults it.
///
/// No type name is read and no representation is chosen here, which is what
/// distinguishes this from the per-position heuristics it replaces (an integer
/// literal used to be typed `Int`, or `Double`, or `Integer` depending on which
/// site was looking at it).
fn infer_literal(
    ctx: &mut Ctx,
    class: &str,
    e: &Expr,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    let span = e.span();
    let v = ctx.fresh_vty();
    let id = match &v {
        ValueTy::Var(id) => *id,
        _ => unreachable!("a fresh literal type is a variable"),
    };
    // The FIRST inference of a span is the authoritative one: a definition group
    // types every body TWICE (a second pass re-infers with the real schemes so
    // signal port counts are right), and that second pass makes FRESH variables
    // for the same literals. Keeping the later variable would let the second
    // pass's `Num a` default to `Integer` even though the first pass had already
    // unified it with `Int` through the annotation beside it — `1 + (2 :: Int)`
    // lowered as mixed-kind arithmetic. Each pass is the same judgement about the
    // same source text, so the first answer is the one the substitution carries.
    //
    // The variable is recorded BEFORE the unification below because a position
    // that fixes the type immediately (`(2 :: Int)`) leaves no unresolved
    // variable to remember afterwards — and that is precisely the case lowering
    // must honour.
    if ctx.final_pass {
        // WITHIN the final pass the LAST inference of a span wins: the
        // dispatcher types an operand once to probe its type and the
        // application rule then types it again against the method's parameter,
        // and the second inference is the one whose variable the finished
        // program carries.
        ctx.literal_vars.insert((span.start, span.end), id);
    }
    if let Some(exp) = expected {
        unify_value(&ctx.env, &v, &exp, &mut ctx.subst, span)?;
    }
    // The residual names the literal's class variable, so a later unification of
    // that variable is visible to stages 2 and 3.
    ctx.residual.push(Residual {
        class: class.to_string(),
        var: id,
        span,
        literal: true,
        from: None,
    });
    Ok(ArrowTy::value(ctx.subst.resolve_value(&v)))
}

/// Infer an expression with an optional **expected value type**. Used for
/// result-directed typeclass dispatch (`mempty`, `pure`, `return`): a method
/// whose signature has no class-var-applied argument is resolved by the type it
/// is expected to produce. `None` means "unknown" — such a method then errors
/// with "expected type unknown".
/// Infer `e`, recording the RESOLVED result at `e`'s span in
/// [`Ctx::value_tys`].
///
/// This is Task 10's one channel: lowering has no unification substitution, so
/// it asks inference for an answer through the maps that remain
/// (`literal_tys`, `literal_instances`, `dict_selections`, `decl_schemes`).
/// Recording the type of EVERY expression, keyed by its span, gives lowering
/// the same answer everywhere.
///
/// The consolidation is DONE. Five maps have been deleted, each after proving
/// it either had no reader (`TypedModule::value_tys`) or answered the same
/// thing `value_tys` does at the same span (`decl_param_tys`,
/// `runst_payload_tys`) or was a projection of `decl_schemes` (`fn_param_tys`,
/// `shared_cell_result_tys`). What remains is listed above, and each entry
/// survives because its question is NOT "what is the type of this expression"
/// — it is "which declaration", "which class instance", or "what is this
/// literal".
/// Instantiate a `Forall` polytype at a USE site: fresh flexible metas for the
/// binders, its constraints pushed as residuals, and its body returned.
fn instantiate_forall(ctx: &mut Ctx, p: &PolyTy, span: Span) -> ValueTy {
    let mut repl: HashMap<TypeVarId, ValueTy> = HashMap::new();
    let mut vars: Vec<(TypeVarId, String)> = Vec::with_capacity(p.vars.len());
    for (id, name) in &p.vars {
        let fresh = ctx.fresh_id();
        repl.insert(*id, ValueTy::Var(fresh));
        vars.push((fresh, name.clone()));
    }
    let body = subst_bound_vars(&p.body, &repl);
    for (class, v) in &p.constraints {
        if let Some(ValueTy::Var(id)) = repl.get(v) {
            ctx.residual.push(Residual {
                class: class.clone(),
                var: *id,
                span,
                literal: false,
                from: None,
            });
        }
    }
    body
}

/// Replace bound type variables in a polytype body with `repl` (a nested
/// forall that rebinds an id shadows the outer substitution).
/// [`subst_bound_vars`] exposed for lowering's `Forall` instantiation at an
/// application site (a polymorphic lambda argument specialized to the actual
/// argument type).
pub(crate) fn subst_bound_vars_pub(ty: &ValueTy, repl: &HashMap<TypeVarId, ValueTy>) -> ValueTy {
    subst_bound_vars(ty, repl)
}

fn subst_bound_vars(ty: &ValueTy, repl: &HashMap<TypeVarId, ValueTy>) -> ValueTy {
    match ty {
        ValueTy::Var(v) | ValueTy::TyConVar(v) => {
            repl.get(v).cloned().unwrap_or_else(|| ty.clone())
        }
        ValueTy::TyConApp(f, args) => {
            let head = repl
                .get(f)
                .cloned()
                .unwrap_or_else(|| ValueTy::TyConVar(*f));
            let args: Vec<ValueTy> = args.iter().map(|a| subst_bound_vars(a, repl)).collect();
            match head {
                ValueTy::Var(id) | ValueTy::TyConVar(id) => ValueTy::TyConApp(id, args),
                ValueTy::Con(sym, owner, pre) => {
                    let mut all = pre;
                    all.extend(args);
                    ValueTy::Con(sym, owner, all)
                }
                other => ValueTy::TyConApp(0, vec![other]),
            }
        }
        ValueTy::Thunk(a, r) => {
            ValueTy::thunk(subst_bound_vars(a, repl), subst_bound_vars(r, repl))
        }
        ValueTy::Con(n, owner, args) => ValueTy::Con(
            *n,
            *owner,
            args.iter().map(|a| subst_bound_vars(a, repl)).collect(),
        ),
        ValueTy::Forall(p) => {
            let mut inner = repl.clone();
            for (id, _) in &p.vars {
                inner.remove(id);
            }
            ValueTy::Forall(Box::new(PolyTy {
                vars: p.vars.clone(),
                constraints: p
                    .constraints
                    .iter()
                    .map(|(c, v)| {
                        let v2 = match inner.get(v) {
                            Some(ValueTy::Var(id)) | Some(ValueTy::TyConVar(id)) => *id,
                            _ => *v,
                        };
                        (c.clone(), v2)
                    })
                    .collect(),
                body: subst_bound_vars(&p.body, &inner),
            }))
        }
        ValueTy::UnboxedTuple1(a) => ValueTy::UnboxedTuple1(Box::new(subst_bound_vars(a, repl))),
        ValueTy::UnboxedTuple2(a, b) => ValueTy::UnboxedTuple2(
            Box::new(subst_bound_vars(a, repl)),
            Box::new(subst_bound_vars(b, repl)),
        ),
        ValueTy::UnboxedTuple3(a, b, c) => ValueTy::UnboxedTuple3(
            Box::new(subst_bound_vars(a, repl)),
            Box::new(subst_bound_vars(b, repl)),
            Box::new(subst_bound_vars(c, repl)),
        ),
        _ => ty.clone(),
    }
}

/// Check the inner expression `e` against a `Forall` expectation: skolemize
/// the polytype, type the expression under its body, check the result against
/// the body, and verify the scope's residual demands against the forall's
/// givens. The expression's type is reported as the original `Forall`.
fn infer_against_forall(
    ctx: &mut Ctx,
    e: &Expr,
    p: &PolyTy,
    span: Span,
) -> Result<ArrowTy, CompileError> {
    let mark = ctx.fresh_id();
    let level = ctx.subst.skolem_scopes.len() + 1;
    let names: Vec<String> = p.vars.iter().map(|(_, n)| n.clone()).collect();
    // Spell the whole checked polytype including its context (`forall a. Eq a
    // => a -> Bool`) so diagnostics name the expected type as written.
    let ctx_constraints: Vec<String> = p
        .constraints
        .iter()
        .map(|(class, v)| {
            let name = p
                .vars
                .iter()
                .find(|(id, _)| id == v)
                .map(|(_, n)| n.clone())
                .or_else(|| ctx.subst.rigid_name.get(v).map(|(_, n)| n.clone()))
                .unwrap_or_else(|| "*".to_string());
            format!("{class} {name}")
        })
        .collect();
    let ctx_label = if ctx_constraints.is_empty() {
        format!(
            "the type expected by the context: forall {}. {}",
            names.join(" "),
            ctx.env.type_spelling(&p.body)
        )
    } else {
        format!(
            "the type expected by the context: forall {}. {} => {}",
            names.join(" "),
            ctx_constraints.join(", "),
            ctx.env.type_spelling(&p.body)
        )
    };
    let mut repl: HashMap<TypeVarId, ValueTy> = HashMap::new();
    let mut skolems: Vec<(TypeVarId, String)> = Vec::new();
    for (id, name) in &p.vars {
        let sk = ctx.fresh_id();
        repl.insert(*id, ValueTy::Var(sk));
        skolems.push((sk, name.clone()));
    }
    let body = subst_bound_vars(&p.body, &repl);
    // Instantiate constraints through the skolem map (a constraint over an
    // outer binder stays on that binder's id).
    let constraints: Vec<(String, TypeVarId)> = p
        .constraints
        .iter()
        .map(|(class, v)| {
            let id = match repl.get(v) {
                Some(ValueTy::Var(sk)) | Some(ValueTy::TyConVar(sk)) => *sk,
                _ => *v,
            };
            (class.clone(), id)
        })
        .collect();
    let scope = crate::types::ty::SkolemScope {
        mark,
        skolems: skolems.clone(),
        level,
    };
    let saved_scopes = ctx.subst.skolem_scopes.clone();
    let saved_names = ctx.subst.skolem_name.clone();
    let saved_given = ctx.given.clone();
    let residual_mark = ctx.residual.len();
    ctx.subst.skolem_scopes.push(scope.clone());
    for (sk, name) in &skolems {
        ctx.subst
            .skolem_name
            .insert(*sk, (name.clone(), ctx_label.clone()));
    }
    for (class, sk) in &constraints {
        let name = skolems
            .iter()
            .find(|(id, _)| id == sk)
            .map(|(_, n)| n.clone())
            .unwrap_or_default();
        ctx.given.push(GivenVar {
            class: class.clone(),
            name,
            ty: ValueTy::Var(*sk),
            id: Some(*sk),
        });
    }
    let inner = infer_expr_expected(ctx, e, Some(body.clone()));
    let checked = match inner {
        Ok(t) => check_type_against(ctx, &t.vty, &body, span).map(|_| t),
        Err(err) => Err(err),
    };
    // Residuals created in this scope that sit on one of its skolems must be
    // entailed by the active givens (this forall's constraints); entailed ones
    // are discharged, unentailed ones are reported at the rigid variable.
    // Residuals on flexible metas / outer variables stay for the normal stages.
    let mut unentailed: Option<(String, TypeVarId)> = None;
    if checked.is_ok() {
        let mut kept = Vec::new();
        // A nested check (e.g. a deferred definition body or an inlined
        // instance) may have restored the residual store below our mark, so
        // clamp: there are simply no residuals of ours to inspect in that case.
        let start = residual_mark.min(ctx.residual.len());
        let body_residuals: Vec<Residual> = ctx.residual.drain(start..).collect();
        for r in body_residuals {
            let resolved = ctx.subst.resolve_value(&ValueTy::Var(r.var));
            let sk = match &resolved {
                ValueTy::Var(v) | ValueTy::TyConVar(v) => Some(*v),
                ValueTy::TyConApp(v, _) => Some(*v),
                _ => None,
            };
            let Some(sk) = sk else {
                kept.push(r);
                continue;
            };
            if !skolems.iter().any(|(id, _)| *id == sk) {
                kept.push(r);
                continue;
            }
            let witnessed = ctx
                .given
                .iter()
                .any(|g| g.id == Some(sk) && ctx.env.entails(&g.class, &r.class, ctx.module));
            if witnessed {
                continue;
            }
            if unentailed.is_none() {
                unentailed = Some((r.class.clone(), sk));
            }
        }
        ctx.residual.extend(kept);
    }
    // Restore the typing context unconditionally.
    ctx.subst.skolem_scopes = saved_scopes;
    ctx.subst.skolem_name = saved_names;
    ctx.given = saved_given;
    let checked = checked?;
    if let Some((class, sk)) = unentailed {
        let name = skolems
            .iter()
            .find(|(id, _)| *id == sk)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| "a".into());
        return Err(CompileError::Type {
            msg: format!(
                "no witness for `{class}` at the rigid type variable `{name}` bound by \
                 {ctx_label} (add `({class} {name})` to the context of the expected \
                 polymorphic type)"
            ),
            span,
        });
    }
    Ok(ArrowTy::value(ValueTy::Forall(Box::new(p.clone()))))
}

/// Check that an expression's type `actual` inhabits `expected` (a type with
/// no top-level `Forall`, already skolemized if it came from one). An `actual`
/// that is itself a `Forall` is instantiated at the use before unifying.
fn check_type_against(
    ctx: &mut Ctx,
    actual: &ValueTy,
    expected: &ValueTy,
    span: Span,
) -> Result<(), CompileError> {
    let actual = ctx.subst.resolve_value(actual);
    let actual = match actual {
        ValueTy::Forall(p) => instantiate_forall(ctx, &p, span),
        other => other,
    };
    unify_value(&ctx.env, &actual, expected, &mut ctx.subst, span)
}

fn infer_expr_expected(
    ctx: &mut Ctx,
    e: &Expr,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    // ONE function, recursively: the type-record and the shape dispatch live
    // together so no caller can run the dispatch and forget to record (a split
    // into wrapper + `_inner` did exactly that while the `do` trampoline was
    // being built — the continuation was inferred through `_inner` and every
    // expression inside it lost its `span -> type` entry).
    //
    // HIGHER-RANK EXPECTATION: an expected type that resolves to a `Forall` is
    // checked by SKOLEMIZING its binders (rigid variables at a new scope
    // level), giving its constraints as GIVEN witnesses, and typing the
    // expression under the resulting body type. After the expression is typed
    // its type is checked against the body, the scope's residual demands are
    // checked against the givens, and the expression's own type is reported as
    // the original `Forall` (so a checked lambda/value keeps its polymorphic
    // type for later uses and for `value_tys`).
    let span = e.span();
    if let Some(exp) = expected.as_ref() {
        let resolved = ctx.subst.resolve_value(exp);
        if let ValueTy::Forall(p) = resolved {
            let result = infer_against_forall(ctx, e, &p, span);
            if let Ok(ref t) = result {
                if t.arity_in() == 0 && t.arity_out() == 1 {
                    if !ctx.literal_vars.contains_key(&(span.start, span.end)) {
                        ctx.value_tys
                            .insert((span.start, span.end), ValueTy::Forall(p.clone()));
                    }
                }
            }
            return result;
        }
    }
    let ty = match e {
        // `do` never reaches this pass: the desugaring pass eliminates it. The
        // arm is unreachable-by-construction and says so rather than silently
        // treating a block as something else.
        Expr::Do { span, .. } => {
            return Err(CompileError::Unsupported(format!(
                "`do` must be desugared before inference ({span:?})"
            )));
        }
        Expr::NumericLit(crate::ast::NumericLit::Integer(_), _) => {
            infer_literal(ctx, "Num", e, expected)
        }
        Expr::NumericLit(crate::ast::NumericLit::Fractional(..), _) => {
            infer_literal(ctx, "Fractional", e, expected)
        }
        Expr::Void(_) => Ok(ArrowTy::value_channel(ValueTy::unit_ty(&ctx.env))),
        // THE REFERENCE'S QUALIFIER decides the scope (§5.5.2).
        //
        // `owner` is `Some(m)` for a name copied out of module `m` — an inlined
        // body, whose free names belong to ITS module, never the caller's. It is
        // `None` for an ordinary source-written name.
        //
        // MEASURED, and the whole reason the `__`-prefix reservation existed: with
        // the qualifier dropped here, the Prelude's `show x = __show_double x`
        // was typed under `Main`, so `builtin_decl("__show_double", Main)` was
        // `None` and the call reported "unknown collection op `__show_double`".
        // The reservation papered over it by answering every `__` name from
        // `Compiler` regardless of context — which also made those names visible
        // to programs.
        Expr::Ref(name, owner, span) => infer_ref_owned(ctx, name, *owner, *span, expected),
        // Unary minus keeps the operand's type: `-3` is an `Int`, `-3.0` a
        // `Double`, `-3 :: Integer` an `Integer`. Haskell 2010 spells it
        // `negate x`, whose `Num` dictionary is a later stage's slot
        // projection; the operand unification is what makes a mixed
        // `-(1) + 1.0` a type error. The expected type is threaded through, so
        // an `Integer`-expected literal under the minus types as an `Integer`
        // instead of defaulting to `Int` and failing the annotation's
        // unification.
        Expr::Neg(inner, _span) => infer_expr_expected(ctx, inner, expected),
        Expr::Annot { expr, ty, span } => {
            // `e :: T` (Haskell 2010 §3.12). The annotation pins the inner
            // expression's type and the whole node takes the declared type:
            // that is what makes `(1 :: Int) + 1.0` a `Fractional Int`-style
            // mismatch instead of silently retyping the literal. The type is
            // a compile-time construct — nothing about it survives to
            // lowering.
            let ann = annot_type_vty(ctx, ty);
            let inner = infer_expr_expected(ctx, expr, Some(ann.clone()))?;
            unify_value(&ctx.env, &inner.vty, &ann, &mut ctx.subst, *span)?;
            Ok(ArrowTy::value(ctx.subst.resolve_value(&ann)))
        }
        Expr::Apply { callee, arg, span } => match callee.as_ref() {
            // A named callee keeps the name-dispatched rule (builtin signature,
            // class method, user scheme, kernel fallback).
            //
            // ONE ARGUMENT — THIS NODE'S (Haskell 2010 §4.3.3). `f a b` is
            // ALREADY `Apply(Apply(Ref f, a), b)` in the AST: the parser's
            // currying pass did that, so this node applies `arg` and the OUTER
            // node applies the next argument to the RESULT. There is no n-ary
            // application in the language, and none is reconstructed here.
            //
            // `flatten_apply` used to be called here, collecting the whole spine
            // back into a list. That is a Rust-boundary device (a builtin or
            // foreign operation collects its operands because the call it makes
            // is n-ary) and it may be used for CONSTRUCTORS, whose payload is a
            // field list — never to rebuild an application the language does not
            // have. MEASURED: rebuilding it here meant an imported declaration
            // was applied to the spine through the generic fallback, where only
            // the first argument was consumed and the rest were dropped.
            Expr::Ref(name, callee_owner, _) => {
                // THE QUALIFIER travels with the callee (§5.5.2): an inlined
                // body dispatches in ITS module's scope, not the caller's.
                // MEASURED: the Prelude's `show x = __show_double x` is typed
                // with `ctx.module = Main`, so without this the builtin
                // declaration was looked up in `Main` and the call reported
                // "unknown collection op `__show_double`".
                infer_apply_impl_owned(
                    ctx,
                    name,
                    *callee_owner,
                    std::slice::from_ref(arg),
                    *span,
                    expected,
                )
            }
            // Any other callee (a projection, a lambda, an application result)
            // has no name to dispatch on: infer the callee as a function value
            // and apply THIS node's one argument to it. The next node applies
            // the next argument to the result.
            _ => infer_apply_expr(ctx, callee, std::slice::from_ref(arg), *span, expected),
        },
        // A Prelude-internal kernel, bound at parse time. Its typing rule lives
        // in [`infer_kernel`], shared with the name-based fallback, so this node
        // and a hand-built application of the same kernel cannot disagree.
        // `Char` is `data Char = C# Char#` (GHC's own declaration), so a
        // character literal has the declared application, not a leaf.
        Expr::Ch(_, _) => Ok(ArrowTy::value_channel(ValueTy::builtin_ty(
            &ctx.env,
            "Char",
            Vec::new(),
        ))),
        Expr::Let {
            decls,
            body,
            span: _,
        } => {
            // THE EXPECTATION CHANNEL into a `let` block.
            //
            // Haskell 2010 §4.4.1.2: `let` bindings are generalised ONLY when
            // they are a binding GROUP whose variables are free in the body —
            // and even then, the position the whole `let` fills constrains it
            // through the body. rill generalised unconditionally, so
            // `let one = fromInteger 1 in Ratio { num: one }` made `one` the
            // polymorphic `forall a. Num a => a`, and the record field's `Int`
            // then could not bind it (OD-56). Measured before this change:
            // the same literal written DIRECTLY in the field was accepted.
            //
            // The channel: when the `let` is FULLY applied (arity 0 -> 1) and
            // the position supplies a concrete expectation, type every binding
            // MONOMORPHICALLY against that expectation's decomposition, and the
            // body against the expectation itself. A multi-binding group and a
            // function-valued `let` keep the generalising path — their shape is
            // a different judgement and is not narrowed here.
            // A `let` IS a nested scope (Haskell 2010 §3.17), and its scope
            // covers the BODY as well as the bindings. So the block brackets BOTH:
            //
            //     push ── type the bindings ── type the body ── pop
            //
            // Typing the group through the `nested = true` flag alone popped the
            // scope when the GROUP ended, i.e. before the body — so a body that
            // referenced a `let`-bound name reported `unknown identifier`.
            // Measured: `(||) False y = y` (a clause whose parameter is aliased
            // by `let y = $arg1 in y`) failed exactly that way.
            ctx.push_scope();
            infer_decl_group_scoped_at(ctx, decls, false, expected.as_ref())?;
            let ty = infer_expr_expected(ctx, body, expected)?;
            ctx.pop_scope();
            Ok(ty)
        }
        // A RECORD LITERAL takes the type its POSITION demands. Without this it
        // typed as `Double` always, so a record-typed parameter could never
        // accept one: `eq_parametric { bands: … }` reported "cannot unify value
        // type Double with Con(\"EqConfig\", [])". The position names the
        // constructor (`EqConfig`) and each supplied field must inhabit its
        // A record CONSTRUCTION names its constructor, so the type is known
        // without help from the position — the node carries what the old
        // detached `Record` had to guess at, and the `Double` fallback below
        // existed only because it could not.
        Expr::Ctor {
            ctor,
            owner,
            fields,
            span,
        } => {
            // THE CONSTRUCTOR'S NAME RESOLVES WHERE ITS TEXT WAS WRITTEN
            // (§5.5.2). `ctx.module` is whoever is typing, which for an inlined
            // instance body is the CALLER — measured: the Prelude's
            // `Monad IO` body `IO (\w -> (w, x))`, typed in a program that
            // declares `data Tuple2 = MyPair Double`, resolved `(w, x)` through
            // the PROGRAM's `Tuple2` (arity 0), producing `Con(Tuple2, [])`.
            let ctor_scope = if *owner == crate::types::ty::ModuleId::default() {
                ctx.module
            } else {
                *owner
            };
            // The DECLARED fields of this constructor, with the type parameters
            // freshened so a parameterized record (`Tuple2 a b`,
            // `data Kleisli m a b`) unifies against the values instead of
            // pinning to the declaration's placeholder ids.
            // The registry is keyed by the TYPE, so a constructor whose name
            // differs from it (`data R = Mk { x }`) must be resolved first.
            // Resolve the TYPE from the module that DECLARES the constructor,
            // not from the reader's scope: a user `data Tuple2` shadows the type
            // NAME, but `(,)` still belongs to the builtin `Tuple2`.
            let (ty_name, ty_owner) = ctx
                .env
                .type_owner_of_ctor(ctor, ctor_scope)
                .unwrap_or_else(|| (ctor.to_string(), ctor_scope));
            let info = ctx.env.data_of(&ty_name, ty_owner).cloned();
            // EVERY declared field, in DECLARATION ORDER. A positional
            // constructor (`data P = P Int Int`, and every tuple) has fields
            // with no name, and those are exactly the ones the construction
            // supplies by position — dropping them made `(1, 2)` look like a
            // constructor with no fields at all.
            // THE CONSTRUCTOR MUST BE FOUND BY NAME. Falling back to the type's
            // FIRST constructor made a user `data Tuple2 = T Double` answer for
            // `(1, 0)`: the tuple's constructor is `(,)`, which that type does
            // not declare, so the fallback described ONE field and the arity
            // check refused a legal tuple. A construction names a constructor;
            // if the name is not one of the type's, it is not a construction.
            let ctor_fields: Option<Vec<(Option<String>, ValueTy)>> = match &info {
                Some(crate::types::ty::DataInfo::Data(ctors)) => {
                    ctors.iter().find(|c| c.name == *ctor).map(|c| {
                        c.fields
                            .iter()
                            .map(|f| (f.name.clone(), f.ty.clone()))
                            .collect()
                    })
                }
                _ => None,
            };
            // A newtype is a data type with one constructor and one field
            // (Haskell 2010 §4.1.3 draws no distinction for construction), so
            // its single `target` is the field list here too. This is the case
            // that used to fail: `ST { unST: … }` reached the `data` path only,
            // found nothing, and fell through to `Double`.
            let ctor_fields = match ctor_fields {
                Some(f) => Some(f),
                // A newtype with a NAMED field (`newtype Age = Age { unAge: Int }`):
                // its one field is the declared target, under the declared name.
                None => ctx
                    .env
                    .newtype_of(ctor, ctx.module)
                    .map(|info| match (&info.field,) {
                        (Some(fname),) => vec![(Some(fname.clone()), info.field_type(&ctx.env))],
                        // A positional newtype field (`newtype N = N Int`)
                        // still has ONE field; only its name is absent.
                        (None,) => vec![(None, info.field_type(&ctx.env))],
                    }),
            };
            let Some(declared) = ctor_fields else {
                // An OPAQUE declaration (`data World;`) is nameable but has no
                // constructor, so nothing in source can build one. That is a
                // different complaint from "this name has no fields", and the
                // test pins the wording.
                if ctx.env.is_handle(&ty_name, ctx.module) {
                    return Err(CompileError::Type {
                        msg: format!("opaque type `{ty_name}` has no constructors"),
                        span: *span,
                    });
                }
                return Err(CompileError::Type {
                    msg: format!("`{ctor}` is not a constructor, so it has no fields"),
                    span: *span,
                });
            };
            // Every written field must exist, every declared one must be
            // present, and none twice. GHC 9.10.3 measures the duplicate as
            // "Duplicate field name 'x' in record construction", so it is an
            // error rather than last-one-wins (§3.15).
            // A POSITIONAL construction (`P 1 2`, `(1, 2)`) is checked by
            // ARITY: §4.2.1 supplies an n-ary constructor's arguments by
            // position, so there is no name to look up and no duplicate to
            // detect.
            let positional = fields.iter().all(|(n, _)| n.is_none());
            if positional && fields.len() != declared.len() {
                return Err(CompileError::Type {
                    msg: format!(
                        "`{ctor}` takes {} argument(s), but {} were given",
                        declared.len(),
                        fields.len()
                    ),
                    span: *span,
                });
            }
            let mut seen: Vec<&String> = Vec::new();
            for (fname, e) in fields {
                let Some(fname) = fname else { continue };
                if !declared
                    .iter()
                    .any(|(d, _)| d.as_deref() == Some(fname.as_str()))
                {
                    return Err(CompileError::Type {
                        msg: format!("no field `{fname}` in `{ctor}`"),
                        span: e.span(),
                    });
                }
                if seen.contains(&fname) {
                    return Err(CompileError::Type {
                        msg: format!("duplicate field `{fname}` in `{ctor}` constructor"),
                        span: e.span(),
                    });
                }
                seen.push(fname);
            }
            // The result type is the constructor's TYPE, with its parameters
            // resolved from the field values.
            // The ARITY is the TYPE's, not the constructor's: `data R a = Mk {
            // x: a }` makes `Mk` build an `R`, and `type_ctor_arity("Mk")` knows
            // nothing. Asking the constructor name left the result a nullary
            // `R`, which then failed to unify with the annotated `A = R Int`.
            // THE DECLARING MODULE'S ARITY, not the reader's (`ctx.m()`).
            //
            // `type_owner_of_ctor` above already names the module that declares
            // the TYPE (`(,)` → `("Tuple2", Compiler)`), so asking the READER
            // gives a different declaration of one spelling: measured in the
            // Prelude's `Monad IO` body reached from a program with
            // `data Tuple2 = MyPair Double`, `ctx.m().type_ctor_arity("Tuple2")`
            // answered 0 while `type_ctor_arity_in("Tuple2", 3)` answers 2 — so
            // the construction produced `Con(Tuple2, [])` and every `do`/`>>=`
            // failed with "applied to 0 argument(s) on one side and 2 on the
            // other".
            let arity = ctx.env.type_ctor_arity_in(&ty_name, ty_owner).unwrap_or(0);
            let mut args: Vec<ValueTy> = (0..arity).map(|_| ctx.fresh_vty()).collect();
            // `data P a = P { x: a }` vs `P { x: 1.0 }`: unify the declaration's
            // placeholder parameters against the freshened slots, then let each
            // field's value decide.
            let mut placeholder_bindings: HashMap<u32, ValueTy> = HashMap::new();
            for (i, slot) in args.iter_mut().enumerate() {
                let pid = (i + 1) as u32;
                placeholder_bindings.insert(pid, (*slot).clone());
                let _ = slot;
            }
            for (idx, (fname, fty)) in declared.iter().enumerate() {
                // POSITION decides for a positional construction; a NAME
                // decides for a record one.
                let found = if positional {
                    fields.get(idx).map(|(_, e)| e)
                } else {
                    fields
                        .iter()
                        .find(|(n, _)| n.as_deref() == fname.as_deref())
                        .map(|(_, e)| e)
                };
                let Some(e) = found else {
                    // An OMITTED field is legal: GHC 9.10.3 accepts `B { q = 2.0 }`
                    // for `data B = B { f, q }` and reports `-Wmissing-fields`
                    // — a warning, not an error, because the missing field is
                    // simply bottom. rill has no `undefined`, so a construction
                    // that leaves a field out is refused by LOWERING when its
                    // value is actually needed; here it only contributes no
                    // constraint, exactly like a bottom would.
                    continue;
                };
                let want = freshen_placeholders(fty, &mut placeholder_bindings, &mut || {
                    ValueTy::Var(ctx.bump())
                });
                let at = infer_expr_expected(ctx, e, Some(want.clone()))?;
                unify_value(&ctx.env, &at.vty, &want, &mut ctx.subst, e.span())?;
            }
            let resolved: Vec<ValueTy> = args
                .drain(..)
                .map(|t| ctx.subst.resolve_value(&t))
                .collect();
            // THE CONSTRUCTION IS AN EXPRESSION WITH A TYPE, so it is RECORDED
            // like every other one.
            //
            // This arm used to `return` before the shared record at the end of
            // `infer_expr_expected`, so a construction — including every tuple
            // literal, which IS a construction — had no entry. Measured inside
            // `Ix (Tuple2 a b)`'s body: the call was recorded (`4525..4545`) but
            // its parenthesised argument `(lo1, hi1)` (`4536..4545`) was not, so
            // lowering rebuilt the index as `Tuple2 Double Double` from pattern
            // bindings whose type it had to guess, while the answer was
            // `Tuple2 Idx Idx`.
            //
            // The shared record cannot be reached from here (the arm returns),
            // so it is taken here with the same rule: only a finished value
            // (arity 0→1) whose type is fully solved.
            let ctor_ty = ValueTy::Con(ctx.env.intern(&ty_name), ty_owner, resolved.clone());
            let resolved_ctor_ty = ctx.subst.resolve_value(&ctor_ty);
            if !contains_unresolved(&resolved_ctor_ty, &ctx.subst) {
                ctx.value_tys
                    .insert((span.start, span.end), resolved_ctor_ty.clone());
            }
            // The result is the TYPE the constructor belongs to (`Mk { x: 7 }`
            // is an `R`), not the constructor's own spelling.
            Ok(ArrowTy::value_channel(ValueTy::Con(
                ctx.env.intern(&ty_name),
                ty_owner,
                resolved,
            )))
        }
        Expr::ActorParam { default, span, .. } => {
            if let Some(d) = default {
                let ty = infer_expr(ctx, d)?;
                if ty.arity_in() != 0 || ty.arity_out() != 1 {
                    return Err(CompileError::Type {
                        msg: format!(
                            "`?name` default must be a constant expression (0→1), got {:?}",
                            ty
                        ),
                        span: *span,
                    });
                }
            }
            // An actor param ALWAYS reads a `Double`: lowering emits
            // `ValueReadParam`, which allocates `Value::Double` unconditionally
            // (`lower.rs` returns `ValueTy::double_ty(&ctx.env)` for the same expression).
            // Leaving the type as a fresh variable made the surface disagree
            // with the value: measured, `?level` typed as `Var(2)` while `?level
            // + 0.0` typed as `Double`, so `show ?level` resolved `Show` by
            // defaulting the free variable to `Integer` and dispatched to the
            // INTEGER implementation — which then read a `Double` and produced
            // no value at all ("primitive effect StreamWrite has an unbound
            // operand at position 0"). A parameter is a scalar; saying so is the
            // one honest answer.
            Ok(ArrowTy::uniform(0, 1, ValueTy::double_ty(&ctx.env)))
        }
        Expr::FieldProject {
            record,
            field,
            span,
        } => {
            // A result-directed typeclass call in record position (`(arr f).f`)
            // selects its instance by the record type, which only the FIELD
            // name identifies (`unKleisli` → `Kleisli m a b`). When the field
            // names exactly one record type, thread it as the expected type so
            // the record's own inference resolves (an unresolved variable
            // record stays deferred as before).
            let rec_candidates: Vec<String> = ctx
                .env
                .data_entries_from(ctx.module)
                .into_iter()
                .filter_map(|(n, info)| info.field_named(field).map(|_| n))
                .collect();
            let rec_expected = if rec_candidates.len() == 1 {
                let rec_name = &rec_candidates[0];
                // A builtin constructor (`Tuple2 a b`) lives in `ctor_kinds`, not
                // `data_arities`; `type_ctor_arity` is the ONE answer, so the
                // record's type args are FRESH vars, not the placeholder
                // positions `Var(1)`/`Var(2)` from [`DataInfo::Record`] — those
                // placeholders share the id space with live inference vars, so
                // leaking them corrupts the substitution (`p.second` typed as
                // raw `Var(2)`).
                let arity = ctx.m().type_ctor_arity(rec_name).unwrap_or(0);
                let args = (0..arity).map(|_| ctx.fresh_vty()).collect::<Vec<_>>();
                Some(ValueTy::Con(
                    ctx.env.intern(rec_name),
                    ctx.env.tycon_owner_in(rec_name, ctx.module),
                    args,
                ))
            } else {
                None
            };
            let t = match &rec_expected {
                Some(e) => infer_expr_expected(ctx, record, Some(e.clone()))?,
                None => infer_expr(ctx, record)?,
            };
            // record must be a single Value channel of a known Data type
            if t.arity_out() != 1 {
                return Err(CompileError::Type {
                    msg: "field projection requires a data value".into(),
                    span: *span,
                });
            }
            match &t.vty {
                ValueTy::Con(name, _, args) if !ctx.env.is_newtype(&name.as_str(&ctx.env)) => {
                    match ctx.data_of(&name.as_str(&ctx.env)) {
                        // A HANDLE has no fields, and saying so is a different
                        // answer from "no field `x` here".
                        None if ctx.env.is_handle(&name.as_str(&ctx.env), ctx.module) => {
                            Err(CompileError::Type {
                                msg: format!(
                                    "opaque type `{}` has no fields",
                                    ctx.env.name_of(*name)
                                ),
                                span: *span,
                            })
                        }
                        Some(info) => {
                            let fty = info.field_named(field).map(|(_, f)| f.ty.clone());
                            match fty {
                                // Parameterized user data (`data Box a = Box { value: a }`,
                                // `data Kleisli m a b = Kleisli { unKleisli: a -> m b }`):
                                // substitute the record's concrete type args for the
                                // field type's placeholder positions.
                                Some(ft) if !args.is_empty() => {
                                    Ok(ArrowTy::value_channel(substitute_field_params(&ft, args)))
                                }
                                Some(ft) => Ok(ArrowTy::value_channel(ft)),
                                None => Err(CompileError::Type {
                                    msg: format!(
                                        "no field `{field}` in `{}`",
                                        ctx.env.name_of(*name)
                                    ),
                                    span: *span,
                                }),
                            }
                        }
                        None => Err(CompileError::Type {
                            msg: format!("`{}` is not a record type", ctx.env.name_of(*name)),
                            span: *span,
                        }),
                    }
                }
                // A record-style newtype projects its single field, exactly
                // like a record. The guard asks the REGISTRY, because a newtype
                // and a data type share the one `Con` shape: without it every
                // non-record `Con` (`Tuple2`) fell into this arm and reported
                // "unknown newtype `Tuple2`".
                ValueTy::Con(name, _, args) if ctx.env.is_newtype(&name.as_str(&ctx.env)) => {
                    // A record-style newtype projects its single field, exactly
                    // like a record: `newtype Age = Age { unAge :: Int }` makes
                    // `a.unAge` the wrapped value, with the wrapper's parameters
                    // bound to `args`.
                    let info = ctx
                        .env
                        .newtype_info(&name.as_str(&ctx.env))
                        .cloned()
                        .ok_or_else(|| CompileError::Type {
                            msg: format!("unknown newtype `{}`", ctx.env.name_of(*name)),
                            span: *span,
                        })?;
                    if info.field.as_deref() != Some(field) {
                        return Err(CompileError::Type {
                            msg: format!("no field `{field}` in `{}`", ctx.env.name_of(*name)),
                            span: *span,
                        });
                    }
                    let ft = ctx
                        .env
                        .newtype_field_vty(&name.as_str(&ctx.env), args)
                        .ok_or_else(|| CompileError::Type {
                            msg: format!("newtype `{}` has no field type", ctx.env.name_of(*name)),
                            span: *span,
                        })?;
                    Ok(ArrowTy::value_channel(ft))
                }
                ValueTy::Var(_) => {
                    // Deferred record: the record type is not resolved here (a
                    // value function's λ-parameter). When the field uniquely
                    // identifies the record type (`unKleisli` → `Kleisli`, the
                    // `rec_expected` threaded above), the projection type IS
                    // known up to the record's fresh type args — return it so a
                    // let-bound projection types as a Func
                    // (`let u = k.unKleisli in u x`). A truly ambiguous/unknown
                    // record defers to a fresh var, resolved when the function
                    // is called with a concrete argument (`reduce` β-reduces).
                    let field_ty = match &rec_expected {
                        Some(ValueTy::Con(name, _, args)) => ctx
                            .data_of(&name.as_str(&ctx.env))
                            .and_then(|info| info.field_named(field))
                            .map(|(_, ft)| {
                                if args.is_empty() {
                                    ft.ty.clone()
                                } else {
                                    substitute_field_params(&ft.ty, args)
                                }
                            }),
                        _ => None,
                    };
                    match field_ty {
                        Some(ft) => Ok(ArrowTy::value_channel(ft)),
                        None => {
                            let v = ctx.next.get();
                            ctx.next.set(v + 1);
                            Ok(ArrowTy::value_channel(ValueTy::Var(v)))
                        }
                    }
                }
                _ => Err(CompileError::Type {
                    msg: format!("field projection requires a record value (got {:?})", t.vty),
                    span: *span,
                }),
            }
        }
        Expr::FieldUpdate {
            record,
            field,
            value,
            span,
        } => {
            let rt = infer_expr(ctx, record)?;
            if rt.arity_out() != 1 {
                return Err(CompileError::Type {
                    msg: "field update requires a data record".into(),
                    span: *span,
                });
            }
            match &rt.vty {
                ValueTy::Con(name, _, args) => {
                    if ctx.env.is_handle(&name.as_str(&ctx.env), ctx.module) {
                        return Err(CompileError::Type {
                            msg: format!("opaque type `{}` has no fields", ctx.env.name_of(*name)),
                            span: *span,
                        });
                    }
                    let fty = ctx
                        .data_of(&name.as_str(&ctx.env))
                        .and_then(|info| info.field_named(field))
                        .map(|(_, f)| substitute_field_params(&f.ty, args));
                    let fty = match fty {
                        Some(t) => t,
                        None => {
                            return Err(CompileError::Type {
                                msg: format!("no field `{field}` in `{}`", ctx.env.name_of(*name)),
                                span: *span,
                            });
                        }
                    };
                    // COW update: the new value must be a constant or a value
                    // channel whose type matches the declared field type.
                    let vt = infer_const_value(ctx, value)?;
                    unify_value(&ctx.env, &vt, &fty, &mut ctx.subst, value.span())?;
                    Ok(rt)
                }
                ValueTy::Var(_) => {
                    // Deferred record (a value function's λ-parameter): the
                    // field update resolves when the call is β-reduced with a
                    // concrete record. Infer the new value and keep the record
                    // type unresolved.
                    let _ = infer_const_value(ctx, value)?;
                    Ok(rt)
                }
                _ => Err(CompileError::Type {
                    msg: "field update requires a record value".into(),
                    span: *span,
                }),
            }
        }
        Expr::Match {
            scrutinee,
            arms,
            span,
        } => {
            if arms.is_empty() {
                return Err(CompileError::Type {
                    msg: "match requires at least one arm".into(),
                    span: *span,
                });
            }
            // `_` in match-scrutinee position is the identity value wire: it is
            // a Value channel with a fresh value type, pinned to the arm-derived
            // sum type (or a literal arm's scalar type) below by unification.
            // Bare Int/Fractional literals are signal-rate channels in v1 but
            // value-compatible in value positions (mirroring `arm_result_vty`).
            // Derive the arm constructors' sum type BEFORE inferring the
            // scrutinee, so the scrutinee can be inferred with that sum as its
            // expected type. This pins a result-directed method chain's container
            // (`apply (compose (arr f) (arr g)) 3.0` matched by `Just v` → `m :=
            // Maybe`) before the chain's arguments infer, so the instance bodies'
            // `return`/`bind` resolve against the concrete monad.
            // A NEWTYPE arm has no SUM to derive (`sum_types_with_ctor` scans
            // declared data shapes), so the pre-expected type is the wrapper. This
            // is what lets an unsigned `f (Hz q) = …` infer its scrutinee
            // instead of failing before the Newtype arm can run.
            let pre_newtype: Option<ValueTy> = arms.iter().find_map(|a| match a.pattern.shape() {
                Pattern::Ctor(name, _, _) if ctx.env.newtype_of_ctor(name).is_some() => {
                    // The wrapper applied to FRESH variables: a parameterised
                    // newtype (`Box a`) must unify with any payload, not only
                    // with the monomorphic `Box`.
                    let wrapper = ctx.env.newtype_of_ctor(name).unwrap().to_string();
                    let arity = ctx.env.newtype_info(&wrapper).map_or(0, |i| i.arity());
                    let args = (0..arity).map(|_| ctx.fresh_vty()).collect();
                    Some(ValueTy::Con(
                        ctx.env.intern(&wrapper),
                        ctx.env.tycon_owner_in(&wrapper, ctx.module),
                        args,
                    ))
                }
                _ => None,
            });
            let pre_sum: Option<String> = if arms
                .iter()
                .any(|a| matches!(a.pattern.shape(), Pattern::Ctor(_, _, _)))
            {
                let mut candidates: Option<Vec<String>> = None;
                let mut ok = true;
                for a in arms {
                    if let Pattern::Ctor(name, _, _) = a.pattern.shape() {
                        // A newtype constructor is not a sum constructor; it
                        // must not disqualify the sum candidate set.
                        if ctx.env.newtype_of_ctor(name).is_some() {
                            continue;
                        }
                        // The CANDIDATE SET is names only: this walk asks which
                        // sums could the arm belong to, so the declaring module
                        // is not part of the question here.
                        let per_ctor: Vec<String> = sum_types_with_ctor(ctx, name)
                            .into_iter()
                            .map(|(n, _)| n)
                            .collect();
                        if per_ctor.is_empty() {
                            ok = false;
                            break;
                        }
                        candidates = Some(match candidates {
                            None => per_ctor,
                            Some(acc) => acc.into_iter().filter(|n| per_ctor.contains(n)).collect(),
                        });
                    }
                }
                match candidates {
                    Some(v) if ok && v.len() == 1 => Some(v[0].clone()),
                    _ => None,
                }
            } else {
                None
            };
            let pre_expected: Option<ValueTy> = {
                // A SCRUTINEE WHOSE TYPE IS ALREADY KNOWN pins the match; it is
                // not re-guessed from fresh variables.
                //
                // `case b of { ((lo1, lo2), (hi1, hi2)) -> … }` inside
                // `Ix (Tuple2 a b)`'s body: `b` is `Tuple2 Idx Idx`, and that
                // type says every component. Building an expectation from
                // `ctx.fresh_vty()` instead TYPED `b` AGAINST `Tuple2 Var(0)
                // Var(1)`, so the pattern bound `lo1 : Var(0)` — measured
                // exactly that — and the body's own `rangeSize ((lo1, hi1))`
                // was then dispatched at an index type nobody could name.
                //
                // A LOCAL's type is the authority when it exists. The fresh
                // construction stays for the case it was written for: a
                // scrutinee whose type is not known yet, where the arm's
                // constructors are the only clue (`case v of { H -> … }` for an
                // unsigned `f v = …`).
                let known = match scrutinee.as_ref() {
                    Expr::Ref(name, _, _) => ctx.locals.get(name).map(|a| a.vty.clone()),
                    _ => None,
                };
                known.or(pre_newtype).or_else(|| {
                    pre_sum.as_ref().and_then(|n| {
                        // THE SUM'S OWN DECLARATION, not the reader's scope
                        // (`ctx.m()` is the module typing). A wrong 0 here pads
                        // NOTHING and leaves `Con(Tuple2, [])` — measured.
                        let owner = arms.iter().find_map(|a| match a.pattern.shape() {
                            Pattern::Ctor(_, o, _)
                                if *o != crate::types::ty::ModuleId::default() =>
                            {
                                Some(*o)
                            }
                            _ => None,
                        });
                        let arity = owner
                            .zip(arms.iter().find_map(|a| match a.pattern.shape() {
                                Pattern::Ctor(c, _, _) => Some(c.as_str()),
                                _ => None,
                            }))
                            .and_then(|(o, c)| ctx.env.ctor_sum_arity_at(c, o))
                            .or_else(|| ctx.env.type_ctor_arity_in(n, ctx.module));
                        arity.map(|arity| {
                            let mut args: Vec<ValueTy> = Vec::new();
                            while args.len() < arity {
                                args.push(ctx.fresh_vty());
                            }
                            ValueTy::Con(
                                ctx.env.intern(n),
                                ctx.env.tycon_owner_in(n, ctx.module),
                                args,
                            )
                        })
                    })
                })
            };
            let st = match scrutinee.as_ref() {
                Expr::NumericLit(crate::ast::NumericLit::Integer(_), _) => {
                    ArrowTy::value_channel(ValueTy::int_ty(&ctx.env))
                }
                Expr::NumericLit(crate::ast::NumericLit::Fractional(..), _) => {
                    ArrowTy::value_channel(ValueTy::double_ty(&ctx.env))
                }
                _ => infer_expr_expected(ctx, scrutinee, pre_expected)?,
            };
            // The scrutinee must be a single value channel (not a signal buffer).
            if st.arity_out() != 1 {
                return Err(CompileError::Type {
                    msg: "match scrutinee must be a value".into(),
                    span: *span,
                });
            }
            if st.vty.is_buffer(&ctx.env) {
                return Err(CompileError::Type {
                    msg:
                        "match scrutinee cannot be a signal buffer; match requires a value channel"
                            .into(),
                    span: *span,
                });
            }
            let scrutinee_vty = st.vty.clone();
            // Sum or scalar? Resolve the scrutinee type enough to decide.
            // Builtin sums are parameterized (`Maybe a`, `Either a b`):
            // `Nothing` infers as `App("Maybe", [..])` and `head`/`lookup` as
            // `App("Maybe", [t])`, while user sums stay `Data(name, [])`. The
            // scrutinee's sum name is the `App` head (when it is a builtin Sum)
            // or the `Data` name.
            let resolved = ctx.subst.resolve_value(&scrutinee_vty);
            // An opaque value has no constructors or fields to inspect: it
            // cannot be pattern-matched (`data W; f w = case w of { … }`).
            if let ValueTy::Con(name, _, _) = &resolved {
                // A HANDLE is the case with nothing to match against. Asked of
                // the DECLARATION, because a CONTAINER also has no `DataInfo`
                // and matching it is an ordinary "not a sum" error.
                if ctx.env.is_handle(&name.as_str(&ctx.env), ctx.module) {
                    return Err(CompileError::Type {
                        msg: format!("opaque type `{}` cannot be matched", ctx.env.name_of(*name)),
                        span: *span,
                    });
                }
            }
            // A DECLARED type pins the scrutinee to itself; a builtin
            // non-declared constructor (`List`, `Map`) does not, so the arm
            // constructors decide. That is a question about the constructor
            // (`is_declared_data`), not about the type's shape.
            let scrutinee_sum = match &resolved {
                ValueTy::Con(name, _, _)
                    if ctx.env.is_declared_data(&name.as_str(&ctx.env), ctx.module) =>
                {
                    Some(name.as_str(&ctx.env))
                }
                _ => None,
            };
            // A NEWTYPE scrutinee has exactly ONE constructor, so its match is
            // an unwrap, not a dispatch: no sum name to derive, no
            // exhaustiveness set to enumerate. Bind the arms against the
            // wrapper and skip the sum machinery entirely.
            // A NEWTYPE constructor in an arm pins an UNRESOLVED scrutinee to
            // the wrapper, exactly as a sum constructor pins it to its sum. The
            // scrutinee is a fresh variable whenever the pattern itself is what
            // gives it a type (an unsigned `f (Hz q) = …`), which is why the
            // Newtype arm below cannot be reached by the type alone.
            let newtype_scrutinee: Option<ValueTy> = match &scrutinee_vty {
                // Keep the wrapper's ARGUMENTS: `Box Double` is not `Box`, and
                // dropping them made an applied wrapper fail to meet its own
                // pattern (`case b of { Box x -> x }`).
                //
                // A concrete scrutinee type pins the wrapper ONLY when that
                // type IS a newtype — otherwise EVERY sum match would take this
                // branch and skip sum totality entirely (measured:
                // `case True of { True -> 1.0 }` compiled, so a `Bool`/`Maybe`
                // match missing a constructor was silently accepted).
                ValueTy::Con(nw, nw_owner, args) if ctx.env.is_newtype(&nw.as_str(&ctx.env)) => {
                    Some(ValueTy::Con(*nw, *nw_owner, args.clone()))
                }
                ValueTy::Con(..) => None,
                ValueTy::Var(_) => {
                    let mut found: Option<ValueTy> = None;
                    for a in arms {
                        if let Pattern::Ctor(name, _, _) = a.pattern.shape() {
                            if let Some(wrapper) =
                                ctx.env.newtype_of_ctor(name).map(|w| w.to_string())
                            {
                                let arity = ctx.env.newtype_info(&wrapper).map_or(0, |i| i.arity());
                                let args = (0..arity).map(|_| ctx.fresh_vty()).collect();
                                found = Some(ValueTy::Con(
                                    ctx.env.intern(&wrapper),
                                    ctx.env.tycon_owner_in(&wrapper, ctx.module),
                                    args,
                                ));
                                break;
                            }
                        }
                    }
                    found
                }
                _ => None,
            };
            if let Some(ty) = newtype_scrutinee {
                let nw_name = match &ty {
                    ValueTy::Con(nw, _, _) => nw.as_str(&ctx.env),
                    _ => String::new(),
                };
                unify_value(&ctx.env, &scrutinee_vty, &ty, &mut ctx.subst, *span)?;
                let mut result: Option<ValueTy> = None;
                for a in arms {
                    let saved = ctx.locals.clone();
                    bind_pattern(ctx, &a.pattern, &ty, &nw_name, a.span)?;
                    infer_guarded_arm_body(ctx, a, &mut result, expected.clone())?;
                    ctx.locals = saved;
                }
                return Ok(ArrowTy::value_channel(
                    result.unwrap_or(ValueTy::double_ty(&ctx.env)),
                ));
            }
            // A SUM pattern set is only meaningful when every constructor in it
            // belongs to a sum type. If any arm names a NEWTYPE constructor the
            // newtype path above has already handled the match, so reaching
            // here with a newtype arm means the scrutinee was not pinned — do
            // not fall through to the sum resolver, whose `data_types` scan
            // cannot see a newtype and would report it as unknown.
            let has_newtype_arm = arms.iter().any(|a| {
                matches!(a.pattern.shape(), Pattern::Ctor(n, _, _) if ctx.env.newtype_of_ctor(n).is_some())
            });
            if !has_newtype_arm
                && arms
                    .iter()
                    .any(|a| matches!(a.pattern.shape(), Pattern::Ctor(_, _, _)))
            {
                // A constructor pattern requires a sum scrutinee. Derive the
                // sum name from the scrutinee, else from the constructor
                // intersection (a concrete scrutinee type disambiguates ctor
                // names shared across sum types; otherwise an ambiguous or
                // unknown constructor is a deterministic error).
                let sum_name = match &scrutinee_sum {
                    Some(n) => n.clone(),
                    None => {
                        let mut candidates: Option<Vec<String>> = None;
                        for a in arms {
                            if let Pattern::Ctor(name, _, _) = a.pattern.shape() {
                                // The CANDIDATE SET is names only: this walk asks which
                                // sums could the arm belong to, so the declaring module
                                // is not part of the question here.
                                let per_ctor: Vec<String> = sum_types_with_ctor(ctx, name)
                                    .into_iter()
                                    .map(|(n, _)| n)
                                    .collect();
                                if per_ctor.is_empty() {
                                    // A HANDLE declares no constructor at all, so
                                    // an arm naming one is a claim about a type
                                    // that cannot be built — measured as
                                    // `data H; case v of { H -> … }`, which GHC
                                    // rejects at the declaration rather than the
                                    // pattern. Name the handle: "unknown
                                    // constructor" would suggest a typo.
                                    if ctx.env.is_handle(&name, ctx.module) {
                                        return Err(CompileError::Type {
                                            msg: format!(
                                                "opaque type `{name}` has no constructors, so no arm can match it"
                                            ),
                                            span: a.span,
                                        });
                                    }
                                    return Err(CompileError::Type {
                                        msg: format!("unknown constructor `{name}`"),
                                        span: a.span,
                                    });
                                }
                                candidates = Some(match candidates {
                                    None => per_ctor,
                                    Some(acc) => {
                                        acc.into_iter().filter(|n| per_ctor.contains(n)).collect()
                                    }
                                });
                            }
                        }
                        match candidates {
                            Some(v) if v.len() == 1 => v[0].clone(),
                            _ => {
                                return Err(CompileError::Type {
                                    msg: "match arms use constructors of ambiguous or different sum types"
                                        .into(),
                                    span: *span,
                                });
                            }
                        }
                    }
                };
                // Pin the scrutinee's value type to the arm-derived sum type.
                // Builtin sums keep their concrete type args (fresh when the
                // scrutinee carries none); user sums pin to the monomorphic
                // `Data`.
                // THE SCRUTINEE'S OWN ARGUMENTS, never an arity resolved
                // through a scope that may hold a DIFFERENT declaration of the
                // same spelling.
                //
                // `type_ctor_arity(&sum_name)` asks the READER's scope; with a
                // program that declares its own `Tuple2`, the Prelude's own
                // `case p of { (st, a) -> … }` got the USER's arity 0, so the
                // pin was `Con(Tuple2, [])` against a real `Con(Tuple2, [State#
                // World, a])` and the error was `cannot unify Tuple2 with
                // (State# World, a)`.
                //
                // The scrutinee is already typed, so its argument list IS the
                // answer — and NOTHING ELSE IS CONSULTED.
                //
                // This used to pad to `type_ctor_arity(&sum_name)` as well, and
                // that second source is what broke: it resolves the SPELLING in
                // the reader's scope, so a program's `data Tuple2 = MyPair
                // Double` answered arity 0 for the Prelude's own
                // `case p of { (st, a) -> … }` and the pin became
                // `Con(Tuple2, [])`, failing against the real pair. An arity is a
                // property of the DECLARATION, and the scrutinee was built from
                // that declaration — padding it with a DIFFERENT declaration's
                // answer can only be wrong.
                let pin_ty = {
                    let mut args: Vec<ValueTy> = match &scrutinee_vty {
                        ValueTy::Con(_, _, a) => a.clone(),
                        _ => vec![],
                    };
                    let arity = args.len().max(
                        ctx.env
                            .type_ctor_arity_in(&sum_name, ctx.module)
                            .unwrap_or(args.len()),
                    );
                    while args.len() < arity {
                        args.push(ctx.fresh_vty());
                    }
                    ValueTy::Con(
                        ctx.env.intern(&sum_name),
                        ctx.env.tycon_owner_in(&sum_name, ctx.module),
                        args,
                    )
                };
                unify_value(&ctx.env, &scrutinee_vty, &pin_ty, &mut ctx.subst, *span)?;
                let result =
                    check_match_arms(ctx, &sum_name, &pin_ty, arms, *span, expected.clone())?;
                Ok(ArrowTy::value_channel(result))
            } else {
                // Scalar (or unknown) match: literal/Var/Wild patterns only.
                // Pin literal patterns to the scrutinee type; require totality.
                let mut result: Option<ValueTy> = None;
                for a in arms {
                    let saved = ctx.locals.clone();
                    check_scalar_pattern(ctx, &a.pattern, &scrutinee_vty, a.span)?;
                    infer_guarded_arm_body(ctx, a, &mut result, expected.clone())?;
                    ctx.locals = saved;
                }
                check_exhaustive_scalar(ctx, arms, &scrutinee_vty, *span)?;
                Ok(ArrowTy::value_channel(
                    result.unwrap_or(ValueTy::double_ty(&ctx.env)),
                ))
            }
        }
        Expr::Lambda { param, body, span } => {
            // Bind the parameters as value channels and infer the body; the
            // result type is the function type. v1 lambda parameters are
            // structural value types: the returned `Func` signature carries the
            // parameter variables (NOT hardcoded `Double`), so a call site can
            // unify a concrete argument against them — a higher-order parameter
            // (`f` in `twice = fn f x -> f (f x)`) becomes a `Func`, a record
            // parameter (`p` in `pair_map`) becomes its `Data` type. Signal-wire
            // parameters are a later task.
            let saved = ctx.locals.clone();
            let saved_lifting = ctx.method_lifting.clone();
            // A lambda body is a DEFERRED computation: typeclass method calls
            // inside resolve at the lambda's own call sites (with the lambda's
            // params concrete), NOT against the enclosing method-inlining path.
            // Clear the recursion guard so legitimate nested calls of the same
            // method (`ap mf mx = bind mf (\ f -> bind mx (..))`) are not
            // misread as recursion.
            ctx.method_lifting.clear();
            // ONE parameter per node, so one binding site: a curried spelling is
            // a NEST and each level is its own `Lambda`.
            let mut arg_tys: Vec<ValueTy> = Vec::with_capacity(1);
            // When the lambda's expected type is a `Func`, bind each parameter
            // to the corresponding ARGUMENT type (not a fresh Var). This lets a
            // caller thread a concrete element type through: `map (fn x -> x *
            // 0.5) (sine 440.0 0.5 0.0)` unifies `x : Buffer` BEFORE the body infers, so
            // the arithmetic sees a Buffer (not a Var that later conflicts).
            let expected_args = match &expected {
                Some(ty @ ValueTy::Thunk(..)) => {
                    let (flat, _) = crate::types::ty::flatten_thunk(ty);
                    Some(flat.iter().map(|a| (*a).clone()).collect::<Vec<ValueTy>>())
                }
                _ => None,
            };
            let pty = match &expected_args {
                Some(es) => match es.first() {
                    Some(e) => e.clone(),
                    None => ctx.fresh_vty(),
                },
                _ => ctx.fresh_vty(),
            };
            arg_tys.push(pty.clone());
            ctx.locals
                .insert(param.name.clone(), ArrowTy::value_channel(pty));
            // The lambda's BODY is expected to produce the lambda's RESULT type, not
            // the whole `Func` type (which is what the caller expects).
            let body_expected = match expected {
                Some(ValueTy::Thunk(_, ret)) => Some(ret.as_ref().clone()),
                _ => None,
            };
            let bt = infer_expr_expected(ctx, body, body_expected)?;
            ctx.locals = saved;
            ctx.method_lifting = saved_lifting;
            if bt.arity_out() != 1 {
                return Err(CompileError::Type {
                    msg: "lambda body must produce one value".into(),
                    span: *span,
                });
            }
            let ret_ty = bt.vty.clone();
            Ok(ArrowTy::value_channel(nest_thunk(&arg_tys, ret_ty)))
        }
    }?;
    // The RESOLVED type: a variable the substitution has solved reports its
    // solution, which is what a consumer needs. A genuinely polymorphic position
    // stays a variable, and the consumer falls back to its own knowledge (a call
    // site's instantiation).
    let resolved = ctx.subst.resolve_value(&ty.vty);
    if ty.arity_in() == 0 && ty.arity_out() == 1 {
        // A LITERAL'S SPAN BELONGS TO THE LITERAL.
        //
        // `apply_chain` gives each link the span of its own ARGUMENT, so the
        // node that applies `0.0` in `k == 0.0` carries the literal's span --
        // and the RESULT type recorded here (`Bool`) overwrote the literal's own
        // entry (`Var(14)`). Lowering reads this map to answer "what type is
        // this position", so the `0.0` position claimed `Bool` and no
        // `Fractional` instance could be chosen.
        //
        // MEASURED against GHC 9.10.3: `f k = k == 0.0` compiles as
        // `\@a $dEq $dFractional k -> == $dEq k (fromRational $dFractional
        // 0%1)` -- the literal's type IS the operand's (`a`), and the instance
        // arrives as a parameter, never decided inside the body. `literal_tys`
        // and `literal_instances` are the literal's OWN channels and already
        // hold that answer (a solved variable only); this map must not
        // contradict them.
        if !ctx.literal_vars.contains_key(&(span.start, span.end)) {
            ctx.value_tys.insert((span.start, span.end), resolved);
        }
    }
    Ok(ty)
}

fn infer_ref(ctx: &mut Ctx, name: &str, span: Span) -> Result<ArrowTy, CompileError> {
    infer_ref_expected(ctx, name, span, None)
}

/// Resolve a `Ref` with an optional expected value type. A **result-directed**
/// typeclass method (`mempty`, `pure`, `return` — a method whose signature has
/// no class-var-applied argument) is resolved by the expected type's concrete
/// name; without an expected type it errors.
fn infer_ref_expected(
    ctx: &mut Ctx,
    name: &str,
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    infer_ref_owned(ctx, name, ctx.module, span, expected)
}

/// [`infer_ref_expected`] WITH the reference's QUALIFIER.
///
/// `owner` is `Some(m)` for a name copied out of module `m`; every lookup inside
/// resolves from `m` instead of the module being inferred (§5.5.2 — a body
/// belongs to the module that wrote it, not to its inlining site).
fn infer_ref_owned(
    ctx: &mut Ctx,
    name: &str,
    owner: crate::types::ty::ModuleId,
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    // THE SCOPE: the reference's OWNER when it was copied out of a module, else
    // the module being inferred (§5.5.2).
    let from = owner;

    // Result-directed typeclass method: `mempty` / `pure` / `return`. The class
    // variable appears only in the RESULT of the signature, so the instance is
    // selected by the expected result type. `g` (a lambda or match binding) and
    // user definitions shadow class methods.
    if !ctx.locals.contains_key(name) && !ctx.decls.contains_key(name) {
        if let Some(class_name) = ctx.env.class_of_method(name, from) {
            // The CLASS the method belongs to may be AMBIGUOUS here: another
            // visible module may declare a class of the same name (MEASURED:
            // `class Arrow a where …` in a program gives
            // `binding_count("Arrow") == 2`, because the Prelude declares it
            // too). `class_of_method` still answers the METHOD, so an `unwrap`
            // on the class lookup panicked instead of reporting anything. Fall
            // through to the ordinary reference path in that case: the method's
            // own signature is what the call site needs, and §5.5.2 makes the
            // collision a separate diagnostic at the USE.
            let Some(class_info) = ctx.class_of(&class_name).cloned() else {
                return infer_ref_inner_owned(ctx, name, owner, span);
            };
            let sig = class_info
                .methods
                .iter()
                .find(|(m, _)| m == name)
                .map(|(_, s)| s.clone());
            let class_var = class_info.var.clone();
            // Result-directed in the REF path: a method called with no
            // arguments resolves by the expected RESULT type. A function
            // signature whose arguments never mention the class variable
            // (`pure`, `return`) and a bare class-var signature (`mempty: m`)
            // are both result-directed here — a bare `mempty` outside a method
            // call errors with "expected type unknown" (Task 4 Step 5). The
            // arity-0 selector path (`show 1.0`) is handled in `infer_apply`.
            let result_directed = match &sig {
                Some(s) => sig_result_directed(s, &class_var),
                None => false,
            };
            // EXPERIMENT: a method whose class variable sits in a PARAMETER is
            // an ordinary reference — the signature alone decides its type, so
            // the SCHEME path (`infer_ref_inner`, the one every free function
            // takes) is the right answer. Inlining an instance body here is
            // what made the same program depend on how the reference was
            // spelled: `map show (["ab"] :: [String])` was rejected while
            // `let g = show in map g ["ab"]` compiled.
            if !result_directed {
                // Fall through to the ORDINARY REFERENCE path. A method of
                // this shape has its class variable in a PARAMETER, so its
                // signature is a real SCHEME (`Show a => a -> String`) and the
                // reference is an ordinary variable — the same category as a
                // free function (Haskell 2010 §4.3.3). Inlining an instance body
                // here is what made the same program depend on how the
                // reference was spelled: `map show (["ab"] :: [String])` was
                // rejected while `let g = show in map g ["ab"]` compiled.
                let scheme = infer_ref_inner_owned(ctx, name, owner, span)?;
                if let Some(exp) = expected.as_ref() {
                    // The position's demand is the SCHEME's meaning here: its
                    // argument variable must BECOME the expected argument type
                    // (`Var` -> `[Int]` for `map show xs`). Without this the
                    // variable stayed free, the element instance could not be
                    // selected, and stage 3 defaulted it to `Double` — measured:
                    // `show ([[1,2]] :: [[Int]])` printed `[[1.0,2.0]]` (the
                    // ELEMENT's `show` at `Double`) and `show ["ab"]` printed
                    // `[[]]` (not a `Char` at all).
                    unify_value(&ctx.env, &scheme.vty, exp, &mut ctx.subst, span)?;
                }
                return Ok(scheme);
            }
            if result_directed {
                // AN ABSENT EXPECTATION IS NOT AN ERROR: the variable is left
                // OPEN, and the DECISION belongs to the APPLICATION.
                //
                // §4.3.4's default is not inference's to take: it applies where
                // the constraint is AMBIGUOUS — an ambiguity is a property of
                // the position being APPLIED, not of the fact that the type was
                // typed. Inference therefore hands on a live variable (the same
                // shape the `deferred` arm below already builds) and lets the
                // lowering decide, which is where GHC's `default` runs too.
                //
                // MEASURED on GHC 9.10.3 (`-XHaskell2010`):
                //
                //     show (fromInteger 5 + fromInteger 6)  -> `11`, via $fNumInteger
                //     y = fromInteger 5; main = print y     -> `5`,  via $fNumInteger
                let exp = match expected {
                    Some(e) => e,
                    None => ctx.fresh_vty(),
                };
                let sig = sig.as_ref().expect("result-directed sig");
                let cv_var = ctx.fresh_id();
                // The expected type may still be a VARIABLE that a sibling
                // argument will constrain (`mappend mempty 3.5`: `mempty`'s
                // `m` is the same `a` the literal makes `Fractional`). Haskell
                // 2010 COLLECTS that constraint and chooses at the group's
                // close; demanding a concrete type here is choosing too early.
                //
                // So an unresolved selector is not an error: the class
                // variable is unified WITH it (`ClassVarSubst::Var`) and a
                // residual records the demand. Stage 2 will find the instance
                // once the sibling (or the group's default) has fixed the type,
                // and a type no stage fixes is still reported — at the right
                // stage, by `default_residuals`.
                let resolved_exp = ctx.subst.resolve_value(&exp);
                let deferred = matches!(
                    resolved_exp,
                    ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
                );
                let (ty_name, cv_subst) = if deferred {
                    // Keep the class variable live as the expected type itself,
                    // so every later unification of that variable is the
                    // method's class variable.
                    // A CONSTRAINT ON A PARTIALLY APPLIED CLASS VARIABLE IS
                    // STILL A CONSTRAINT.
                    //
                    // `arr :: (b -> c) -> a b c` leaves `a` as the HEAD of an
                    // application, so `resolved_exp` is `TyConApp(a, [b, c])`,
                    // not a bare `Var`. Recording only the bare form meant no
                    // residual existed for `Arrow`, and section 4.5.5 — which
                    // refuses to generalise a constrained, parameterless
                    // binding — had nothing to refuse.
                    //
                    // MEASURED: `lifted = apply (arr (\x -> x * 2.0)) 3.0`
                    // stayed generalised (`vars = [41, 43]`) with
                    // `dict_selections` holding `Arrow@MyKleisli(41)` and NO
                    // residual, so its `m` was open when the body was inlined.
                    // GHC infers `lifted :: MyKleisli Maybe Double Double` from
                    // `probe`'s `case`.
                    let head_var = match &resolved_exp {
                        ValueTy::Var(id) | ValueTy::TyConVar(id) => Some(*id),
                        ValueTy::TyConApp(f, _) => Some(*f),
                        _ => None,
                    };
                    if let Some(id) = head_var {
                        ctx.residual.push(Residual {
                            class: class_name.clone(),
                            var: id,
                            span,
                            literal: false,
                            from: None,
                        });
                    }
                    // A deferred call is a POLYMORPHIC value: the method keeps
                    // its signature's shape, instantiated with the class
                    // variable left as the live sibling variable. There is no
                    // instance body to inline yet — stage 2 picks the instance
                    // once the variable is solved, and lowering asks for the
                    // SAME answer through `dict_selections`.
                    let subst = match &resolved_exp {
                        ValueTy::Var(id) => ClassVarSubst::Var(*id),
                        _ => ClassVarSubst::Ty(resolved_exp.clone()),
                    };
                    // `mempty: m` is a NULLARY method: its VALUE is the class
                    // variable itself. `signature_param_and_result_tys_conv`
                    // reports a nullary signature's result in its FIRST slot
                    // (there is no arrow to split), so the shape is read from
                    // `sig` here rather than guessed from the arity — routing a
                    // bare `m` through the curried application would wrap it in
                    // a `Thunk`, which no class variable can unify with.
                    // `signature_param_and_result_tys_conv` reports `None` for
                    // the result EXACTLY when the signature is not a function
                    // type — a nullary method. That is the reliable signal: a
                    // `sig_arg_count()` on the wrapped spelling can disagree.
                    let mut it = (0..8)
                        .map(|_| ctx.fresh_vty())
                        .collect::<Vec<_>>()
                        .into_iter();
                    let (first, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &subst,
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    let nullary = ret.is_none();
                    if nullary {
                        let value_ty = ret
                            .or_else(|| first.first().cloned())
                            .unwrap_or_else(|| resolved_exp.clone());
                        // Unify with the sibling's variable so the collected
                        // constraints land on ONE type: `mempty`'s `m` and the
                        // literal's `a` must be the same variable, which is what
                        // lets `3.5`'s `Fractional` reach this residual.
                        unify_value(&ctx.env, &value_ty, &resolved_exp, &mut ctx.subst, span)?;
                        return Ok(ArrowTy::value_channel(resolved_exp));
                    }
                    let param_tys = first;
                    let ret = ret.unwrap_or_else(|| resolved_exp.clone());
                    let what = format!("method `{name}` of `{class_name}`");
                    return apply_args_curried(ctx, &param_tys, &ret, &[], span, &what);
                } else {
                    match method_dispatch_key(
                        &ctx.env,
                        from,
                        &class_name,
                        &class_var,
                        sig,
                        &exp,
                        cv_var,
                        || ValueTy::Var(ctx.bump()),
                    ) {
                        Some(pair) => pair,
                        None => {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "cannot resolve method `{name}` of `{class_name}`: the expected type is not concrete"
                                ),
                                span,
                            });
                        }
                    }
                };
                // Primitive instance: kernel-backed, no source body.
                record_selection(
                    ctx,
                    span,
                    &class_name,
                    &selection_evidence(&ctx.env, &cv_subst),
                );
                if ctx
                    .env
                    .instance_of(class_name.as_str(), ty_name.as_str(), from)
                    .map(|i| i.primitive)
                    .unwrap_or(false)
                {
                    // A bare reference: there are no call-site arguments to
                    // unify against, so the method keeps its signature (the
                    // class variable is already solved by `cv_subst`).
                    let param_tys = signature_param_tys(ctx, &class_var, &cv_subst, sig);
                    let mut fresh_ids: Vec<ValueTy> = Vec::new();
                    for _ in 0..8 {
                        fresh_ids.push(ctx.fresh_vty());
                    }
                    let mut it = fresh_ids.into_iter();
                    let (_, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    let ret = ret.unwrap_or_else(|| ctx.fresh_vty());
                    let what = format!("method `{name}` of `{class_name}`");
                    return apply_args_curried(ctx, &param_tys, &ret, &[], span, &what);
                }
                let (_, params, body) = match ctx.env.resolve_method(name, ty_name.as_str(), from) {
                    Some(r) => r,
                    None => {
                        return Err(CompileError::Type {
                            msg: format!("no instance of `{class_name}` for type `{ty_name}`"),
                            span,
                        });
                    }
                };
                // The inline itself is the shared act (see
                // `inline_instance_body`): it binds the instance head arguments
                // from the expected container, takes the recursion guard,
                // restores the head arguments into the parameter types, pushes
                // the instance context as a GIVEN, and types the body against
                // the caller expectation. A bare, result-directed name has no
                // call-site arguments, so `arg_vtys` is empty and the parameter
                // types come from the signature.
                let body_vty = inline_instance_body(
                    ctx,
                    InlineCall {
                        class_name: &class_name,
                        ty_name: &ty_name,
                        container: Some(&exp),
                        method: name,
                        class_var: &class_var,
                        // The class variable stands for the instance HEAD
                        // APPLIED to the arguments that head BINDS
                        // (`instance Arrow (Kleisli m)` → `a := Kleisli m`), so
                        // the body's `a b c` becomes `Kleisli m b c`. Spelling
                        // the bare head dropped those arguments: `arr`'s body
                        // (`Kleisli (\x -> return (f x))`) then learned nothing
                        // about `m`, and `return` reported "the expected type is
                        // not concrete". `exp` — the container that SELECTED this
                        // instance — carries them (`Kleisli Var Var Var`).
                        cv_subst: ClassVarSubst::Ty({
                            let lead: Vec<ValueTy> = match &exp {
                                ValueTy::Con(_, _, a) => {
                                    let n = ctx
                                        .env
                                        .instance_of(&class_name, &ty_name, from)
                                        .map(|i| i.head_args.len())
                                        .unwrap_or(0);
                                    a.iter().take(n).cloned().collect()
                                }
                                _ => Vec::new(),
                            };
                            ValueTy::Con(
                                ctx.env.intern(&ty_name),
                                ctx.env.tycon_owner_in(&ty_name, ctx.module),
                                lead,
                            )
                        }),
                        sig,
                        body: &body,
                        params: &params,
                        arg_vtys: &[],
                        param_bindings: ParamBindings::Signature,
                        body_expected: Some(exp.clone()),
                        span,
                    },
                )?;
                return Ok(ArrowTy::value_channel(body_vty));
            }
            // A NON-result-directed method used as a first-class VALUE
            // (`fold mappend "" xs`) — Haskell 2010 §4.3.3: a class method is
            // an ordinary variable. The instance is selected by the type the
            // surrounding context demands, so dispatch on the concrete types
            // the EXPECTED function signature carries. Without this the bare
            // reference was rejected outright, and `fold mappend` could never
            // work.
            //
            // Candidates come from the expected type's flattened parameter and
            // result types in order; the first one that names a registered
            // instance wins. `mappend :: m -> m -> m` under
            // `Thunk([String], [Thunk([String], [String])])` therefore selects
            // `Monoid String`.
            if let (Some(sig), Some(exp)) = (sig.as_ref(), expected.as_ref()) {
                if let Some((ty_name, cand_ty)) = method_value_dispatch_env(&ctx.env, exp) {
                    // Primitive instance used as a value: kernel-backed.
                    if ctx
                        .env
                        .instance_of(class_name.as_str(), ty_name.as_str(), from)
                        .map(|i| i.primitive)
                        .unwrap_or(false)
                    {
                        let cv_subst0 = ClassVarSubst::Ty(cand_ty.clone());
                        let mut fresh_ids: Vec<ValueTy> = Vec::new();
                        for _ in 0..8 {
                            fresh_ids.push(ctx.fresh_vty());
                        }
                        let mut it = fresh_ids.into_iter();
                        let (param_tys, ret) = signature_param_and_result_tys_conv(
                            &ctx.env,
                            ctx.module,
                            &class_var,
                            &cv_subst0,
                            sig,
                            || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                        );
                        let ret = ret.unwrap_or_else(|| ctx.fresh_vty());
                        let what = format!("method `{name}` of `{class_name}`");
                        return apply_args_curried(ctx, &param_tys, &ret, &[], span, &what);
                    }
                    let (_, params, body) =
                        match ctx.env.resolve_method(name, ty_name.as_str(), from) {
                            Some(r) => r,
                            None => {
                                return Err(CompileError::Type {
                                    msg: format!(
                                        "no instance of `{class_name}` for type `{ty_name}`"
                                    ),
                                    span,
                                });
                            }
                        };
                    // The body is TYPED (not returned): that is what makes the
                    // dispatch legal and records the nested selections. Its own
                    // type is discarded because the method CONTRACT is the class
                    // signature below — `fold mappend …` must compare against
                    // `mappend : m -> m -> m`, not against an implementation's
                    // incidental parameter shapes.
                    inline_instance_body(
                        ctx,
                        InlineCall {
                            class_name: &class_name,
                            ty_name: &ty_name,
                            container: Some(exp),
                            method: name,
                            class_var: &class_var,
                            cv_subst: ClassVarSubst::Ty(cand_ty.clone()),
                            sig,
                            body: &body,
                            params: &params,
                            arg_vtys: &[],
                            param_bindings: ParamBindings::Arguments,
                            body_expected: None,
                            span,
                        },
                    )?;
                    // The method's CONTRACT is its class signature with the
                    // class variable substituted by the dispatched instance —
                    // not the instance body's incidental type, which would make
                    // `fold mappend …` compare against the implementation's own
                    // parameter names.
                    let cv_subst = ClassVarSubst::Ty(cand_ty);
                    let (arg_tys, ret_ty) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || ValueTy::Var(ctx.bump()),
                    );
                    // The method's contract is its curried signature: a
                    // nullary method's single signature type stands alone, a
                    // function-shaped one is the unapplied arrow.
                    if let Some(ret) = ret_ty {
                        let what = format!("method `{name}` of `{class_name}`");
                        return apply_args_curried(ctx, &arg_tys, &ret, &[], span, &what);
                    }
                    return Ok(ArrowTy::value_channel(
                        arg_tys
                            .first()
                            .cloned()
                            .unwrap_or(ValueTy::double_ty(&ctx.env)),
                    ));
                }
            }
        }
    }
    // NOTE — the "numeric constant in a Buffer-expected position is a signal
    // constant" carve-out was REMOVED (OD-69). It let a bound scalar (`c = 440.0`)
    // satisfy a `Buffer` parameter with no conversion at all, which is the same
    // implicit `Double → Buffer` coercion `decl_arg_widens_to` used to permit and
    // is exactly what a buffer being an ORDINARY value forbids. Measured:
    // `g :: FixedBuffer Double -> Int; y :: Double; y = 0.5; g y` was ACCEPT
    // while `g (0.5)` (a literal, typed BEFORE the parameter is seen) was
    // REJECT, so the carve-out was the only difference. The explicit spelling is
    // `g (bufferFromDouble y)`.
    let t = infer_ref_inner_owned(ctx, name, owner, span)?;
    // Thread the expected type into a bare reference whose value type is
    // still an unresolved variable: a local (`k` in `k.unKleisli`) or a
    // definition used through a parameterized function has no type of its
    // own yet, so the surrounding expected type pins it. This is what lets a
    // result-directed/constructor-class method select its instance when its
    // container arrives through a function parameter (`apply (arr f) 3.0`
    // with `apply k x = k.unKleisli x`: `k : Kleisli m a b`, so `arr`
    // resolves over the concrete `Kleisli` head instead of an opaque var).
    //
    // The guard looks at the RAW local type, not the resolved one: the
    // multi-pass inference re-pins a lambda parameter on every pass (pass 2's
    // `k` is already bound to a concrete `Data` in the substitution from pass
    // 1), so skipping when `resolve_value` is concrete would let a let-bound
    // projection (`let u = k.unKleisli in u x`) re-freshen its type vars and
    // sever the parameter↔result link. `unify_value` resolves both sides, so
    // a re-pin is an arg-wise unify, not a clobber.
    if let Some(exp) = expected {
        // A NOMINAL CLASS-VAR MATCHING PATTERN IS NOT A TYPE.
        //
        // `class_var_pattern` spells the container as `Con("f", [a])` so the
        // name-first matcher can recognise it, but that spelling is never a
        // type a caller can commit to. Unifying a local's still-open variable
        // with it (`f xs = length xs`) leaked `Con("f", [a])` into the inferred
        // scheme. Only a real type may pin a bare reference here.
        let nominal_pattern = matches!(
            &exp,
            ValueTy::Con(name, _, _) if !ctx.env.is_type_name(&name.as_str(&ctx.env))
        );
        if !nominal_pattern
            && t.arity_in() == 0
            && t.arity_out() == 1
            && matches!(&t.vty, ValueTy::Var(_))
        {
            unify_value(&ctx.env, &t.vty, &exp, &mut ctx.subst, span)?;
        }
    }
    Ok(t)
}

/// [`infer_ref_inner`] WITH the reference's QUALIFIER: every registry lookup
/// resolves from the module the body came from (§5.5.2), not from the module
/// being inferred.
fn infer_ref_inner_owned(
    ctx: &mut Ctx,
    name: &str,
    owner: crate::types::ty::ModuleId,
    span: Span,
) -> Result<ArrowTy, CompileError> {
    let from = owner;
    // A CONSTRUCTOR reference is handled FIRST: it is a value name, and
    // `data_of` would answer with its OWNER's shape, which would make the
    // constructor look like the type (`False` reported "is a sum type").
    if let Some((owner, owner_module)) = ctx.env.constructor_owner_of(name, from) {
        // The scheme is built from the OWNER's arity and the CONSTRUCTOR's
        // payload, resolved from the module that DECLARED them: `Just` lives in
        // `Compiler`, and looking it up from the reader's chain made its type
        // unbuildable (`Maybe a` "is not a function").
        let (params, ret) = sum_ctor_scheme_from(ctx, &owner, name, owner_module);
        let what = format!("constructor `{name}`");
        return apply_args_curried(ctx, &params, &ret, &[], span, &what);
    }
    // Data-type names are checked before builtins/user decls: `Point` (record
    // type) is a value channel.
    if let Some(info) = ctx.data_of(name) {
        match info {
            // A PRODUCT's type name doubles as its constructor ONLY when the
            // declaration actually names its constructor after the type
            // (`data R = R { x }`). When it does not (`data R = MkR { x }`),
            // the bare name is a TYPE CONSTRUCTOR in term position, which
            // Haskell 2010 §1.4 makes illegal — GHC 9.10.3 answers `Illegal
            // term-level use of the type constructor 'R'`. `data World;`
            // registers `Data([])`, and an empty constructor list is an
            // OPAQUE handle, not a nullary constructor.
            DataInfo::Data(ctors) if ctors.len() == 1 => {
                if ctors[0].name != name {
                    return Err(CompileError::Type {
                        msg: format!("illegal term-level use of the type constructor `{name}`"),
                        span,
                    });
                }
                // The name IS the constructor (`data R = R { x }`), so it is an
                // ordinary curried function of its payload — GHC 9.10.3: `:t R`
                // is `Double -> R`. Returning the bare `Con(R)` made `z = R`
                // type-check as the TYPE and then recurse without bound when the
                // value was forced (measured: stack overflow on `main = z`),
                // because the reference resolved back to itself.
                let (params, ret) = sum_ctor_scheme_from(ctx, name, name, from);
                let what = format!("constructor `{name}`");
                return apply_args_curried(ctx, &params, &ret, &[], span, &what);
            }
            DataInfo::Data(ctors) if ctors.is_empty() => {
                return Err(CompileError::Type {
                    msg: format!("opaque type `{name}` cannot be used as a value"),
                    span,
                });
            }
            DataInfo::Data(_) => {
                return Err(CompileError::Type {
                    msg: format!("`{name}` is a sum type; use one of its constructors"),
                    span,
                });
            }
            DataInfo::Opaque => {
                return Err(CompileError::Type {
                    msg: format!("opaque type `{name}` cannot be used as a value"),
                    span,
                });
            }
        }
    }
    if ctx.env.newtype_of_ctor(name).is_some() {
        return Err(CompileError::Type {
            msg: format!("newtype constructor `{name}` requires one argument"),
            span,
        });
    }
    // Bare zero-argument collection constructors: `list`, `empty_map`,
    // `empty_set` in value position are empty-container builtin calls (the
    // capacity argument was removed — open collections).
    match name {
        "list" => {
            // `list` is the polymorphic empty list: the element type is a
            // fresh var that unifies with the context. `mempty = list` (Monoid
            // List) must be usable at any element type.
            let fresh = ctx.fresh_vty();
            return Ok(ArrowTy::value_channel(ValueTy::builtin_ty(
                &ctx.env,
                crate::types::ty::LIST_TY,
                vec![fresh],
            )));
        }
        _ => {}
    }
    let ctor_sums = sum_types_with_ctor(ctx, name);
    if !ctor_sums.is_empty() {
        // A constructor is an ordinary curried VALUE (Haskell 2010 §4.2.1):
        // `Just :: a -> Maybe a`, `Nothing :: Maybe a`. Its type is built from
        // its sum, so an UNAPPLIED reference is the whole arrow (or, for a
        // nullary constructor, the plain sum value) — exactly what the shared
        // rule returns for zero arguments.
        let (sum_name, owner_module) = if ctor_sums.len() == 1 {
            ctor_sums[0].clone()
        } else {
            // If the ctor name is shared, the ambiguity is reported rather than
            // resolved by map order.
            return Err(CompileError::Type {
                msg: format!("ambiguous constructor `{name}` (declared in multiple sum types)"),
                span,
            });
        };
        // The scheme is built in the module that DECLARES the sum. Passing the
        // READER's module made the payload lookup ask a different declaration of
        // the same name (measured: the user's `data Maybe = MyM Double` answered
        // for the prelude's `Just`, giving a zero-payload scheme).
        let (params, ret) = sum_ctor_scheme_from(ctx, &sum_name, name, owner_module);
        let what = format!("constructor `{name}`");
        return apply_args_curried(ctx, &params, &ret, &[], span, &what);
    }
    // A bare typeclass method reference is an unapplied method call: `show`
    // needs an argument to select the instance. User definitions shadow class
    // methods (a user `eq`/`lt` is a plain function, not the builtin Eq/Ord
    // method), so this only fires when no decl/local of that name exists.
    if !ctx.locals.contains_key(name) && !ctx.decls.contains_key(name) {
        if let Some(class_name) = ctx.env.class_of_method(name, from) {
            // A PRIMITIVE method is an ordinary curried value
            // (`(+) :: Num a => a -> a -> a`): a bare `(+)` or a partial
            // `(+) 1.0` is legal Haskell 2010 (§4.3.3). Only a method whose
            // instance needs a body to select still requires an argument.
            let sig = ctx.class_of(&class_name).and_then(|c| {
                c.methods
                    .iter()
                    .find(|(m, _)| m == name)
                    .map(|(_, s)| s.clone())
            });
            if let Some(sig) = sig {
                let class_var = ctx
                    .class_of(&class_name)
                    .map(|c| c.var.clone())
                    .unwrap_or_default();
                // A LIVE class variable with a recorded demand, not the old
                // `u32::MAX` SENTINEL: the sentinel produced
                // `Thunk([Var(4294967295)], [ret])`, a type nothing could unify
                // with. The variable must survive to the stage-2/3 solver.
                let cv_var = ctx.fresh_id();
                ctx.residual.push(Residual {
                    class: class_name.clone(),
                    var: cv_var,
                    span,
                    literal: false,
                    from: None,
                });
                let mut fresh_ids: Vec<ValueTy> = Vec::new();
                for _ in 0..8 {
                    fresh_ids.push(ctx.fresh_vty());
                }
                let mut it = fresh_ids.into_iter();
                let (param_tys, ret) = signature_param_and_result_tys_conv(
                    &ctx.env,
                    ctx.module,
                    &class_var,
                    &ClassVarSubst::Var(cv_var),
                    &sig,
                    || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                );
                let ret = ret.unwrap_or_else(|| ctx.fresh_vty());
                let what = format!("method `{name}` of `{class_name}`");
                return apply_args_curried(ctx, &param_tys, &ret, &[], span, &what);
            }
            return Err(CompileError::Type {
                msg: format!("method `{name}` of `{class_name}` requires an argument"),
                span,
            });
        }
    }
    if matches!(name, "sin" | "cos" | "tan" | "sqrt" | "exp" | "ln" | "tanh") {
        // A math builtin is an ordinary unary VALUE function, not a signal
        // arrow: `abs b : Buffer` over a buffer, `abs 1.0 : Double` over a
        // scalar. The parameter and result are the same type.
        let s = ctx.fresh_vty();
        return Ok(ArrowTy::value(ValueTy::thunk(s.clone(), s)));
    }
    if matches!(name, "min" | "max" | "atan2") {
        // Binary math builtin: a curried value function of two arguments.
        let s = ctx.fresh_vty();
        let ty = nest_thunk(&[s.clone(), s.clone()], s);
        return Ok(ArrowTy::value(ty));
    }
    // A LANGUAGE PRIMITIVE used as a VALUE: its scheme IS the declared
    // signature, so a bare reference needs no separate table (and `map fold`
    // works because the arity comes from the signature).
    if let Some(sig) = ctx.env.builtin_sig(name, from).cloned() {
        // INSTANTIATE, do not read structurally: a declared signature's free
        // lower-case names are implicitly quantified (`length :: [a] -> Int`),
        // so a bare `[a]` must become fresh unification variables — `vty_of_expr`
        // answers `None` for an unbound `a` and the name then read as unknown.
        let mut vars: HashMap<String, ValueTy> = HashMap::new();
        if let Ok(vty) = instantiate_builtin_sig_vty(ctx, &sig, &mut vars) {
            return Ok(ArrowTy::value_channel(vty));
        }
    }
    // Foreign (FFI) declaration: type through the language-side signature. A bare
    // ref is valid when every param is a signal channel (no scalar params yet).
    if let Some((fowner, fsig)) = ctx.env.value_decl(name, from).and_then(|(o, d)| match d {
        crate::ast::Decl::Foreign { sig, .. } => Some((o, sig.clone())),
        _ => None,
    }) {
        if let Some(sig) = crate::types::ffi::ffi_sig_from_typeexpr(&ctx.env, name, &fsig, fowner) {
            if sig
                .roles(&ctx.env)
                .iter()
                .all(|r| matches!(r, Some(crate::types::ffi::FfiSlot::Buffer)))
            {
                // A bare FFI ref is a Buffer ARROW (`Buffer -> … -> Buffer`),
                // not a signal arrow: signals are Buffer values, so a bare
                // `integrator` is a first-class function value (HOF: `map
                // (fn x -> integrator x) (sine 440.0 0.5 0.0)`). Mirrors the partial
                // application typing in the FFI apply arm.
                let n_sig = sig.params.len();
                let bufs = ctx.env.buffer_vty().clone();
                return Ok(ArrowTy::value_channel(nest_thunk(
                    &vec![bufs; n_sig],
                    ctx.env.buffer_vty().clone(),
                )));
            }
        }
    }
    // A NULLARY builtin signature (`stdout : () -> OutputStream String`):
    // a bare reference is a zero-argument call, returning the signature's
    // result. (`write` takes arguments, so it only appears as Apply.) An outer
    // `forall` prefix is stripped first, since those binders are the
    // scheme's.
    if let Some(sig) = ctx.env.signature(name).cloned() {
        let mut cur = &sig;
        while let crate::ast::TypeExpr::TForall(_, inner) = cur {
            cur = inner;
        }
        if let crate::ast::TypeExpr::TFunc(params, ret) = cur {
            if params.is_empty() {
                let v = type_expr_to_vty(ctx, ret)?;
                return Ok(ArrowTy::value_channel(v));
            }
        }
    }
    if let Some(t) = ctx.locals.get(name) {
        return Ok(t.clone());
    }
    // THE MODULE'S SCHEME, from ONE of two places.
    //
    // `ctx.decls` holds THIS module's names while it is being inferred — a
    // `Placeholder` (§4.5.2 phase 1) is not `Final` yet and therefore cannot
    // come from the registry. For a name this module did NOT declare, the
    // registry is the authority: `env.modules[owner].values` is where a module
    // stores what it declares, and `resolve` is how §5.5.2 says which module
    // that is. MEASURED without the fallback: `map` as a VALUE was
    // `unknown identifier`, because it was absent from the copied seed list
    // although `Compiler` declares it and `prelude` imports it.
    let own = ctx.decls.get(name).cloned();
    let scheme = own.or_else(|| {
        // THE DECLARING module, not the one the name is VISIBLE through: a
        // re-export makes `Prelude` answer `resolve`, and `Prelude.values` has
        // no entry for a name it merely re-exports. MEASURED:
        // `import Prelude (head); x = head [1.0]` → `unknown identifier cons`.
        let owner = ctx.env.declaring_module_visible_from(name, from)?;
        ctx.env.value_scheme(name, owner).cloned()
    });
    if let Some(scheme) = scheme {
        // A bare reference instantiates the definition's scheme, giving the
        // reference that definition's FUNCTION type — `at1` is
        // `Array i e -> e`, so a bare `at1` is a function value of that type,
        // not an unknown signature. Substituting an empty `Thunk([], [])` here
        // severed the ONE link between a definition and its use: the scheme's
        // constraints were never pushed, so a reference carried no class demand
        // and every call site through it had to GUESS the dictionary. Spec
        // §3.3 states the rule this restores — a constraint is a PARAMETER, and
        // a reference is where the parameter is passed.
        let (t, constraints) = ctx.instantiate_with_constraints(&scheme);
        for (class, var) in constraints {
            ctx.residual.push(Residual {
                class,
                var,
                span,
                literal: false,
                // THE DEFINITION THIS REFERENCE NAMED. The variable above is a
                // FRESH copy made by instantiation — `g = at` produced
                // `Var(13)` while `at`'s scheme holds `Var(8)` — so nothing
                // downstream can find the scheme from it. Carrying the name
                // lets a diagnostic print the SHAPE and show which position the
                // variable occupies, as GHC does:
                // ``Relevant bindings include g :: Array i0 e -> i0 -> e``.
                from: Some(name.to_string()),
            });
        }
        return Ok(t);
    }
    // A type-scope binding: a constraint-instance head arg (`instance (Monad m)
    // => … → m := Maybe`). Referencing it as a VALUE resolves to the type.
    if let Some(vty) = ctx.head_arg(name) {
        return Ok(ArrowTy::value_channel(vty.clone()));
    }
    // A RECORD FIELD SELECTOR is an ordinary function of its record (Haskell
    // 2010 §4.2.1): `data P = P { x :: Double }` introduces `x :: P -> Double`,
    // and `newtype Age = Age { unAge :: Int }` does the same. The record's own
    // parameters stay as fresh variables, so one selector serves every
    // instantiation (`data Box a = Box { unBox :: a }` gives `unBox :: Box t -> t`).
    if let Some(selector) = field_selector_scheme(ctx, name) {
        return Ok(selector);
    }
    // A name TWO modules declare is not unknown — it is AMBIGUOUS, and GHC
    // reports the collision at the use (Haskell 2010 §5.5.2), naming both
    // entities. `class Show` in a module that imports the Prelude is exactly
    // this case: the flat class table used to REPLACE the Prelude's entry, so
    // the collision was invisible and `show` resolved. With declarations owned
    // per module both exist, and "unknown identifier" would be the wrong
    // diagnosis — the name is declared twice, not absent.
    let declaring: Vec<&str> = ctx
        .env
        .declarations_of(name)
        .map(|b| ctx.env.module_name(b.module))
        .collect();
    if declaring.len() > 1 {
        return Err(CompileError::Type {
            msg: format!(
                "Ambiguous occurrence `{name}` (declared in {})",
                declaring.join(" and ")
            ),
            span,
        });
    }
    Err(CompileError::Type {
        msg: format!("unknown identifier `{name}`"),
        span,
    })
}

/// The type of a record field SELECTOR used as a value, or `None` when `name` is
/// not a declared field of exactly one record.
///
/// `data P = P { x :: Double }` yields `P -> Double`. A parameterised record
/// (`data Box a = Box { unBox :: a }`) yields `Box t -> t` with `t` fresh, and its
/// field type's `Var(k)` placeholders are substituted with those fresh
/// variables — the same substitution a projection performs, so the selector and
/// `p.unBox` cannot disagree.
///
/// A name used by MORE THAN ONE record is not resolved: GHC 9.10.3 rejects the
/// declaration itself (`Multiple declarations of 'x'`), so guessing here would
/// hide a declaration error rather than express the standard.
fn field_selector_scheme(ctx: &mut Ctx, name: &str) -> Option<ArrowTy> {
    if ctx.env.field_is_ambiguous(name, ctx.module) {
        return None;
    }
    let (record, _idx, field_ty) = ctx.env.record_of_field(name, ctx.module)?;
    let arity = ctx.m().type_ctor_arity(&record).unwrap_or(0);
    // The record's type arguments: fresh variables, ONE per parameter, so the
    // result type and the argument type share them.
    let args: Vec<ValueTy> = (0..arity).map(|_| ctx.fresh_vty()).collect();
    let arg_ty = if ctx.env.is_newtype(&record) {
        ValueTy::Con(
            ctx.env.intern(&record),
            ctx.env.tycon_owner_in(&record, ctx.module),
            args.clone(),
        )
    } else {
        ValueTy::Con(
            ctx.env.intern(&record),
            ctx.env.tycon_owner_in(&record, ctx.module),
            args.clone(),
        )
    };
    let result_ty = if args.is_empty() {
        field_ty
    } else {
        super::infer::substitute_field_params(&field_ty, &args)
    };
    Some(ArrowTy::value_channel(ValueTy::thunk(arg_ty, result_ty)))
}

/// Resolve the definition a func value dispatches to.
///
/// A func value binding (`f = double`) is a bare `Decl::Eval` whose body is a bare
/// `Ref` to another definition; chains (`g = f`) follow the body refs until a
/// definition that is itself not a func value is reached (the referenced
/// definition, with λ-parameters). The structural `ValueTy::Thunk` no longer
/// carries the referenced name, so it is recovered from the AST bodies here.
/// (A later task replaces this with signature-based dispatch.)
fn func_target(ctx: &Ctx, name: &str) -> String {
    let mut cur = name.to_string();
    for _ in 0..=ctx.decls.len() {
        let is_func_value = ctx
            .decls
            .get(cur.as_str())
            .is_some_and(|s| matches!(s.ty.vty, ValueTy::Thunk(_, _)));
        match ctx.decls.get(cur.as_str()).and_then(|s| s.body.as_ref()) {
            // Follow the alias ONLY while the referenced name is itself a
            // definition. A body that names a BUILTIN (`plus = (+)`) has no
            // scheme to instantiate: stopping here types the call from the
            // alias's own scheme, which is the builtin operator's curried
            // signature.
            Some(Expr::Ref(next, _, _))
                if is_func_value && ctx.decls.contains_key(next.as_str()) =>
            {
                cur = next.clone();
                continue;
            }
            _ => return cur,
        }
    }
    cur
}

/// Convert a builtin-signature type expression to a concrete `ValueTy`.
/// `TName` resolves through the env; `TApp` builds `App(head, args)`; a `TFunc`
/// becomes `ValueTy::Thunk`. Used by the builtin-sig
/// application (their types are ordinary, unlike `runST`'s forall).
fn type_expr_to_vty(ctx: &mut Ctx, te: &crate::ast::TypeExpr) -> Result<ValueTy, CompileError> {
    // The SECOND conversion path (with [`sig_ty_to_vty`]) — and one the task's
    // "two converters, one rule" warning names explicitly. Guarded with the same
    // single rule, so neither can accept a `* -> *` in a `*` position.
    ctx.env.check_type_kind(te, Span::new(0, 0))?;
    type_expr_to_vty_inner(ctx, te)
}

/// [`type_expr_to_vty`] without the kind guard — the recursion body.
fn type_expr_to_vty_inner(
    ctx: &mut Ctx,
    te: &crate::ast::TypeExpr,
) -> Result<ValueTy, CompileError> {
    // ONE CONVERSION RULE — see `sig_ty_to_vty_inner`.
    //
    // This was the converter WITHOUT a `vars` map, so two occurrences of two
    // DIFFERENT signature variables became one variable in some paths and two in
    // others; the measured symptom was `arr :: (b -> c) -> a b c` typing as
    // `a b b`, which made a record projection fail. `conv` owns the rule; this
    // is it with no class variable to substitute and a fresh-ids supply drawn
    // from the caller's own substitution (`ctx.fresh_vty`).
    //
    // The one thing THIS converter needs beyond `conv` is the region-token arm:
    // `s` inside `runST (fn s -> …)` resolves through the CALLER's locals, so a
    // builtin signature naming the enclosing region's `s` is not a fresh type
    // variable. That check is kept here, before delegating.
    if let crate::ast::TypeExpr::TName(n) = te {
        if let Some(t) = ctx.locals.get(n) {
            if matches!(t.vty, ValueTy::TyConVar(_)) {
                return Ok(t.vty.clone());
            }
        }
    }
    if matches!(te, crate::ast::TypeExpr::TForall(_, _)) {
        return Err(CompileError::Type {
            msg: "a forall-typed signature cannot be applied as a plain builtin".into(),
            span: Span::new(0, 0),
        });
    }
    let mut vars: HashMap<String, ValueTy> = HashMap::new();
    // `bump` allocates from a `Cell` through a SHARED borrow, so the id supply
    // and `&ctx.env` can be held at once — `fresh_vty` needs `&mut ctx` and
    // would make the two borrows overlap.
    let module = ctx.module;
    let env: &TypeEnv = &ctx.env;
    let mut fresh = || ValueTy::Var(ctx.bump());
    Ok(conv(
        env,
        module,
        "",
        &ClassVarSubst::Ctor(String::new(), Vec::new()),
        &mut vars,
        &mut fresh,
        te,
    ))
}

/// declared type: a lowercase placeholder (`a`, `b`, `s`) that no declaration
/// resolves. The registry is the single answer — this is the type-variable arm
/// of [`TypeEnv::type_entry`], not a private name list.
fn is_builtin_sig_var(ctx: &Ctx, name: &str) -> bool {
    // A signature's FREE lower-case name is a type variable, whether or not the
    // registry has met it as one. Haskell 2010 §4.1.2 binds an unbound type
    // variable IMPLICITLY (`length :: [a] -> Int` quantifies `a`), so a
    // declaration written in `Compiler` needs no `forall` around it.
    //
    // MEASURED: without this, the first `Decl::Builtin` with an implicit
    // variable (`length`) failed with "unknown type name `a`" — the registry
    // only knew `a` as a variable after some OTHER signature mentioned it.
    ctx.env.is_type_variable(name)
        || name
            .chars()
            .next()
            .is_some_and(|c| c.is_lowercase() || c == '_')
}

/// Convert a builtin signature to a `ValueTy`, INSTANTIATING its type variables.
///
/// A `TForall` binder is stripped and each bound name — like each remaining
/// free type-variable name (`a`, `b`, …) — is replaced by one fresh inference
/// variable, consistently within the signature, so `a -> ST s (STRef s a)`
/// keeps `s`/`a` linked. The call site then unifies the instantiation with the
/// argument and result types; inside `runST (\s -> …)` the instantiated region
/// variable unifies with the enclosing region's `TyConVar`, which is exactly
/// what makes an escaping `STRef s a` a compile-time error.
///
/// Binders are hoisted over the whole call by [`hoist_forall_binders`] before
/// this runs, so a `TForall` in result position still shares its variable with
/// the parameters.
///
/// A name that resolves through the caller's locals to a region phantom is
/// left as that phantom (mirroring [`type_expr_to_vty`]); declared type names
/// and primitives resolve through the environment as usual.
fn instantiate_builtin_sig_vty(
    ctx: &mut Ctx,
    te: &crate::ast::TypeExpr,
    vars: &mut HashMap<String, ValueTy>,
) -> Result<ValueTy, CompileError> {
    // The THIRD path: `builtin_sigs` are assembled in Rust, so they never pass
    // the program-level walk. Guarded with the same single rule.
    ctx.env.check_type_kind(te, Span::new(0, 0))?;
    // The signature's OUTERMOST forall is the scheme's quantifier: instantiate
    // it with fresh inference variables (one per binder, shared via `vars`).
    // Only a forall NESTED inside the type is a `ValueTy::Forall` polytype.
    let mut cur = te;
    while let crate::ast::TypeExpr::TForall(bound, inner) = cur {
        for n in bound {
            vars.entry(n.clone()).or_insert_with(|| ctx.fresh_vty());
        }
        cur = inner;
    }
    instantiate_builtin_sig_vty_inner(ctx, cur, vars)
}

/// [`instantiate_builtin_sig_vty`] without the kind guard — the recursion body.
fn instantiate_builtin_sig_vty_inner(
    ctx: &mut Ctx,
    te: &crate::ast::TypeExpr,
    vars: &mut HashMap<String, ValueTy>,
) -> Result<ValueTy, CompileError> {
    use crate::ast::TypeExpr;
    match te {
        TypeExpr::TName(n) => {
            if let Some(t) = vars.get(n) {
                return Ok(t.clone());
            }
            if let Some(t) = ctx.locals.get(n) {
                if matches!(t.vty, ValueTy::TyConVar(_)) {
                    return Ok(t.vty.clone());
                }
            }
            if is_builtin_sig_var(ctx, n) {
                let v = ctx.fresh_vty();
                vars.insert(n.clone(), v.clone());
                return Ok(v);
            }
            ctx.env
                .vty_of_name_in(n, ctx.module)
                .ok_or_else(|| crate::types::ty::unknown_type_name(n))
        }
        TypeExpr::TApp(head, args) => {
            // A synonym HEAD expands to its target (`type L = List` makes
            // `L Int` mean `List Int`), so both spellings denote one type.
            let (head, args) = ctx.env.expand_alias_head(head, args.clone());
            let mut targs = Vec::with_capacity(args.len());
            for a in args {
                targs.push(instantiate_builtin_sig_vty_inner(ctx, &a, vars)?);
            }
            // One representation: a declared type and a builtin constructor
            // both build the one `Con` application — through the ONE converter,
            // so a BUFFER constructor (`FixedBuffer Double`) becomes
            // the buffer type here exactly as it does in a source
            // signature. Building `Con("FixedBuffer", …)` by hand made a
            // builtin signature spell the buffer type differently from every
            // other signature, and the two shapes refused to unify.
            Ok(ctx.env.ctor_application(&head, targs))
        }
        TypeExpr::TFunc(args, ret) => {
            let mut targs = Vec::with_capacity(args.len());
            for a in args {
                targs.push(instantiate_builtin_sig_vty_inner(ctx, a, vars)?);
            }
            Ok(nest_thunk(
                &targs,
                instantiate_builtin_sig_vty_inner(ctx, ret, vars)?,
            ))
        }
        TypeExpr::TForall(bound, inner) => {
            // A NESTED forall in a builtin signature is a polytype (the
            // signature's outermost forall is handled by the scheme builder /
            // call instantiation). Fresh per-call variables for its binders,
            // kept out of the caller's `vars` map.
            let mut inner_vars = vars.clone();
            let mut poly_vars: Vec<(TypeVarId, String)> = Vec::with_capacity(bound.len());
            for name in bound {
                let v = ctx.fresh_id();
                inner_vars.insert(name.clone(), ValueTy::Var(v));
                poly_vars.push((v, name.clone()));
            }
            let (constraints, body_te) = match inner.as_ref() {
                TypeExpr::TConstrained(cs, body) => {
                    let cons = cs
                        .iter()
                        .filter_map(|(class, vname)| match inner_vars.get(vname) {
                            Some(ValueTy::Var(id)) | Some(ValueTy::TyConVar(id)) => {
                                Some((class.clone(), *id))
                            }
                            Some(ValueTy::TyConApp(id, _)) => Some((class.clone(), *id)),
                            _ => None,
                        })
                        .collect();
                    (cons, body.as_ref())
                }
                other => (Vec::new(), other),
            };
            let body = instantiate_builtin_sig_vty_inner(ctx, body_te, &mut inner_vars)?;
            for (name, ty) in inner_vars.iter() {
                if !bound.iter().any(|b| b == name) && !vars.contains_key(name) {
                    vars.insert(name.clone(), ty.clone());
                }
            }
            Ok(ValueTy::Forall(Box::new(PolyTy {
                vars: poly_vars,
                constraints,
                body,
            })))
        }
        // The class context is not enforced yet; the value type is the body's.
        TypeExpr::TConstrained(_, inner) => instantiate_builtin_sig_vty_inner(ctx, inner, vars),
        TypeExpr::TUnboxedTuple1(a) => Ok(ValueTy::UnboxedTuple1(Box::new(
            instantiate_builtin_sig_vty_inner(ctx, a, vars)?,
        ))),
        TypeExpr::TUnboxedTuple2(a, b) => Ok(ValueTy::UnboxedTuple2(
            Box::new(instantiate_builtin_sig_vty_inner(ctx, a, vars)?),
            Box::new(instantiate_builtin_sig_vty_inner(ctx, b, vars)?),
        )),
        TypeExpr::TUnboxedTuple3(a, b, c) => Ok(ValueTy::UnboxedTuple3(
            Box::new(instantiate_builtin_sig_vty_inner(ctx, a, vars)?),
            Box::new(instantiate_builtin_sig_vty_inner(ctx, b, vars)?),
            Box::new(instantiate_builtin_sig_vty_inner(ctx, c, vars)?),
        )),
    }
}

/// Whether a type expression mentions a variable name anywhere.
pub(crate) fn type_expr_mentions(te: &crate::ast::TypeExpr, var: &str) -> bool {
    match te {
        crate::ast::TypeExpr::TName(n) => n == var,
        crate::ast::TypeExpr::TApp(head, args) => {
            head == var || args.iter().any(|a| type_expr_mentions(a, var))
        }
        crate::ast::TypeExpr::TFunc(args, ret) => {
            args.iter().any(|a| type_expr_mentions(a, var)) || type_expr_mentions(ret, var)
        }
        crate::ast::TypeExpr::TForall(_, inner) => type_expr_mentions(inner, var),
        crate::ast::TypeExpr::TConstrained(_, inner) => type_expr_mentions(inner, var),
        crate::ast::TypeExpr::TUnboxedTuple1(a) => type_expr_mentions(a, var),
        crate::ast::TypeExpr::TUnboxedTuple2(a, b) => {
            type_expr_mentions(a, var) || type_expr_mentions(b, var)
        }
        crate::ast::TypeExpr::TUnboxedTuple3(a, b, c) => {
            type_expr_mentions(a, var) || type_expr_mentions(b, var) || type_expr_mentions(c, var)
        }
    }
}

/// Whether a method signature is result-directed: a `TFunc` whose arguments
/// never mention the class variable (`pure a`, `return x`) resolves by the
/// expected result type; a bare (non-function) signature (`mempty: m`) is also
/// result-directed. A `TForall` binder is stripped and the same test re-runs
/// on the inner type. NOTE: the binder-shadowing corner (`forall a. a -> b` in
/// `typeclass C a`) is deferred to R2 (free-vars) — the binder is stripped
/// without alpha-renaming, so a quantified variable that shadows the class var
/// is mis-read as the class var.
pub(crate) fn sig_result_directed(sig: &crate::ast::TypeExpr, class_var: &str) -> bool {
    match sig {
        crate::ast::TypeExpr::TForall(_, inner) => sig_result_directed(inner, class_var),
        crate::ast::TypeExpr::TConstrained(_, inner) => sig_result_directed(inner, class_var),
        crate::ast::TypeExpr::TFunc(args, _) => {
            args.iter().all(|a| !type_expr_mentions(a, class_var))
        }
        _ => true,
    }
}

/// Flatten a curried application chain rooted at a bare `Ref` name into
/// `(name, [args…])`. `f a b` parses as
/// `Apply(Apply(Ref f, [a]), [b])`; this returns `("f", [a, b])`.
/// Returns `None` when the chain root is not a bare reference, or a node in the
/// chain applies other than exactly one argument.
/// Apply a RESULT value of type `head_ty` to `surplus` arguments, one at a time
/// (Haskell 2010 §4.3.3), returning the final `ArrowTy`.
///
/// Used when a call supplies more arguments than the callee's declared arity:
/// the declared application produces `head_ty`, and the remaining arguments are
/// ordinary applications of THAT value. Each step unifies one argument against
/// the current function type's parameter and moves to its result.
///
/// `what` names the callee in the diagnostic, matching GHC's shape
/// ("The function 'Just' is applied to two visible arguments, but its type
/// 'a -> Maybe a' has only one").
fn infer_chain_over(
    ctx: &mut Ctx,
    _head: &Expr,
    head_ty: &ValueTy,
    surplus: &[Expr],
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    infer_chain_over_named(ctx, head_ty, surplus, span, expected, "the function")
}

fn infer_chain_over_named(
    ctx: &mut Ctx,
    head_ty: &ValueTy,
    surplus: &[Expr],
    span: Span,
    expected: Option<ValueTy>,
    what: &str,
) -> Result<ArrowTy, CompileError> {
    let mut cur = ctx.subst.resolve_value(head_ty);
    for arg in surplus {
        let (args, rets) = match &cur {
            ValueTy::Thunk(..) => crate::types::ty::flatten_thunk(&cur),
            // The method's result is NOT a function, so applying more arguments
            // to it is the over-application the arity rule reports — the same
            // judgement, made after the declared arguments were consumed.
            other => {
                return Err(CompileError::Type {
                    msg: format!(
                        "{what} is applied to more arguments than its type takes: \
                         its result `{}` is not a function",
                        ctx.env.type_spelling(&other)
                    ),
                    span,
                })
            }
        };
        let Some(param) = args.first().cloned() else {
            return Err(CompileError::Type {
                msg: "over-applied value has no parameter".into(),
                span,
            });
        };
        let at = infer_expr_expected(ctx, arg, Some(param.clone()))?;
        unify_value(&ctx.env, &at.vty, &param, &mut ctx.subst, span)?;
        cur = ctx.subst.resolve_value(&rets);
        // More than one argument left: the result must still be callable, which
        // the loop's own head check enforces on the next iteration.
    }
    let final_ty = ctx.subst.resolve_value(&cur);
    if let Some(exp) = expected {
        unify_value(&ctx.env, &final_ty, &exp, &mut ctx.subst, span)?;
    }
    Ok(ArrowTy::value(ctx.subst.resolve_value(&final_ty)))
}

/// [`uncurry_name_chain`] WITH the head reference's QUALIFIER.
///
/// The qualifier is what an inlined body carries, and dropping it here made every
/// name-dispatched arm resolve the callee from the CALLER's module. MEASURED:
/// the Prelude's `show x = __show_double x` arrived as
/// `Ref("__show_double", Some(Compiler))`, and the call still asked
/// `builtin_decl("__show_double", Main)` — `None` — reporting "unknown
/// collection op `__show_double`".
fn uncurry_name_chain_owned(e: &Expr) -> Option<(String, Vec<&Expr>, crate::types::ty::ModuleId)> {
    match e {
        Expr::Ref(name, owner, _) => Some((name.clone(), Vec::new(), *owner)),
        Expr::Apply { callee, arg, .. } => {
            let (name, mut chain, owner) = uncurry_name_chain_owned(callee)?;
            chain.push(arg);
            Some((name, chain, owner))
        }
        _ => None,
    }
}

/// The constructor name at the root of an application chain, if any: the
/// callee of `Just 1 2`'s outer application is `Just 1`, whose root is `Just`.
fn constructor_ref_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Ref(name, _, _) => Some(name.clone()),
        Expr::Apply { callee, .. } => constructor_ref_name(callee),
        _ => None,
    }
}

/// `(expr) a b` — apply a closure-valued expression. Infer the callee, unify it
/// against a fresh `Func` signature, infer and check args, return the result.
/// `expected` is the expression's expected result type; it is forwarded to a
/// name-based chain (a result-directed method chain keeps its expected type) and
/// threaded into the callee as a `Func` signature for the generic runtime path.
fn infer_apply_expr(
    ctx: &mut Ctx,
    callee: &Expr,
    args: &[Expr],
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    // Un-curry a chain rooted at a bare name (`Apply(Apply(Ref f, [a]), [b])`
    // from the parser's currying pass) back to the name-based form so the
    // name-dispatched arms (FFI builtins, collection ops, typeclass methods,
    // definitions) see the full argument list. A callee that is not a bare
    // reference (a lambda, a field projection, a nested application of another
    // expression) keeps the generic runtime-application path below.
    //
    // NO NAME-CHAIN RECONSTRUCTION HERE.
    //
    // `infer_apply_expr` used to call `uncurry_name_chain_owned(callee)` and
    // append this node's argument, rebuilding the whole written spine into ONE
    // argument list and handing it to the name-dispatched arms. That undoes the
    // parser's currying: the AST already spells `f a b` as
    // `Apply(Apply(Ref f, a), b)`, so the list existed only to satisfy arms that
    // want arity — and those arms are reached from `Expr::Apply`'s `Expr::Ref`
    // case, one node at a time. Rebuilding it here made the OUTER node re-type
    // the INNER application with the outer node's expected type, so
    // `show (length (map f xs))` typed `map f xs` at `Double` (MEASURED:
    // "no instance of `Foldable` for constructor `Double`").
    //
    // What remains is the generic runtime application: infer the callee as a
    // function value and apply THIS node's one argument to it.
    // Thread the call's expected result type into the callee as a `Func`
    // signature (`Thunk([fresh; arity], [expected])`) so a result-directed
    // method chain in callee position (`(compose …).unKleisli` in a
    // `Just`-matched scrutinee) resolves its instance from the concrete result
    // type before the callee is inferred — mirroring lowering.
    // Thread the expectation into the callee ONLY when the callee is not itself
    // an application. A callee that IS one (`((\y -> y) 1.0) 2.0`) already has
    // its result fixed by its own inference; claiming it is `fresh -> expected`
    // would push a FUNCTION type into that inner application, so `1.0` would be
    // checked against `a -> Double` and the arity error would surface as
    // "no instance of Fractional for a -> Double" instead of the honest
    // "expression expects 1 argument(s), got 2".
    let callee_expected: Option<ValueTy> = match callee {
        Expr::Apply { .. } => None,
        _ => expected.map(|exp| {
            let fresh_args: Vec<ValueTy> = (0..args.len()).map(|_| ctx.fresh_vty()).collect();
            nest_thunk(&fresh_args, exp)
        }),
    };
    let ct = match &callee_expected {
        Some(ce) => infer_expr_expected(ctx, callee, Some(ce.clone()))?,
        None => infer_expr(ctx, callee)?,
    };
    if ct.arity_out() != 1 {
        return Err(CompileError::Type {
            msg: "applied expression must be a value (function)".into(),
            span,
        });
    }
    let cty = ct.vty.clone();
    // A `Forall`-typed callee (a parameter `g :: forall a. a -> a`, a
    // polymorphic local, a data-field projection) is instantiated at the use
    // before its arrow spine is read.
    let cty = match ctx.subst.resolve_value(&cty) {
        ValueTy::Forall(p) => instantiate_forall(ctx, &p, span),
        other => other,
    };
    let (arg_tys, ret_tys) = match ctx.subst.resolve_value(&cty) {
        // A function value is a curried NEST of single-argument thunks
        // (`\a -> \b -> …`), so its total arity comes from flattening.
        ValueTy::Thunk(..) => {
            let resolved = ctx.subst.resolve_value(&cty);
            let (flat, ret) = crate::types::ty::flatten_thunk(&resolved);
            let owned: Vec<ValueTy> = flat.iter().map(|a| (*a).clone()).collect();
            (owned, ret.clone())
        }
        ValueTy::Var(_) => {
            let a = (0..args.len()).map(|_| ctx.fresh_vty()).collect::<Vec<_>>();
            let r = ctx.fresh_vty();
            let wanted = nest_thunk(&a, r.clone());
            unify_value(&ctx.env, &cty, &wanted, &mut ctx.subst, span)?;
            (a, r)
        }
        _ => {
            // A constructor applied to more arguments than its payload takes:
            // `Just 1 2` is `(Just 1) 2`, and `Just 1` is a `Maybe`, not a
            // function. Name the constructor and say what was applied to a
            // non-function, as the constructor's own arity check does.
            let root = constructor_ref_name(callee).unwrap_or_default();
            let ctor = if !root.is_empty()
                && (ctx.env.constructor_owner_of(&root, ctx.module).is_some()
                    || !crate::types::infer::sum_types_with_ctor(ctx, &root).is_empty())
            {
                Some(root)
            } else {
                None
            };
            let msg = match ctor.as_deref() {
                Some(name) => format!(
                    "constructor `{name}` is applied to more arguments than its type takes: `{}` is not a function",
                    ctx.env.type_spelling(&cty)
                ),
                None => "applied expression must be a function value".into(),
            };
            return Err(CompileError::Type { msg, span });
        }
    };
    let ret = ret_tys.clone();
    apply_args_curried(ctx, &arg_tys, &ret, args, span, "expression")
}

/// Unify an application's RESULT type with the caller's expected type before the
/// arguments are inferred. A result-directed method chain whose container is
/// fixed only by its result (`apply (compose (arr f) (arr g)) 3.0` matched by
/// `Just v` → `m := Maybe`) then binds its monad ahead of the argument
/// inference, so the inlined instance bodies' `return`/`bind` resolve by
/// instance. A non-concrete (`Var`) or function-shaped (`Thunk`) expectation is
/// left to the normal call-site unification.
fn pin_result_to_expected(
    ctx: &mut Ctx,
    ret: &ValueTy,
    expected: Option<&ValueTy>,
    span: Span,
) -> Result<(), CompileError> {
    if let Some(exp) = expected {
        let exp = ctx.subst.resolve_value(exp);
        // Any CONCRETE expectation pins the result — not only a `Con`/`Newtype`.
        // Enumerating two variants left the scalar leaf types out, and they are
        // not `Con`s: `Int`, `Double`, `Integer`, `String` and `()` are their own
        // `ValueTy` variants. So `x :: Int; x = mk3 0.0` with
        // `mk3 :: ProbeIx i => Double -> i` unified the class variable with
        // NOTHING, its `ProbeIx` residual stayed open, and the program was
        // rejected as ambiguous — while GHC solves `i := Int` from the position.
        //
        // The predicate is the same one lowering uses to decide whether a type
        // can name an instance (`is_concrete_ty`): an unresolved variable or a
        // function type pins nothing.
        if is_concrete_vty(&exp) {
            let ret = ctx.subst.resolve_value(ret);
            unify_value(&ctx.env, &ret, &exp, &mut ctx.subst, span)?;
        }
    }
    Ok(())
}

/// Whether a value type carries no unresolved variable — the SAME judgement as
/// lowering's `is_concrete_ty`, stated once for inference.
///
/// A function type is not concrete HERE even when its parts are: an expectation
/// of `a -> b` must not force a call's result to be a function, because the call
/// may still be a partial application whose remainder the signature describes.
fn is_concrete_vty(t: &ValueTy) -> bool {
    match t {
        ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..) | ValueTy::Thunk(..) => {
            false
        }
        ValueTy::Dict(_) => false,
        // A polytype is not a concrete data type: it must be instantiated
        // before an instance can be named.
        ValueTy::Forall(_) => false,
        ValueTy::Con(_, _, args) => args.iter().all(is_concrete_vty),
        ValueTy::UnboxedTuple1(a) => is_concrete_vty(a),
        ValueTy::UnboxedTuple2(a, b) => is_concrete_vty(a) && is_concrete_vty(b),
        ValueTy::UnboxedTuple3(a, b, c) => {
            is_concrete_vty(a) && is_concrete_vty(b) && is_concrete_vty(c)
        }
        _ => true,
    }
}

/// Type a call to a class-constrained definition WITHOUT inlining its body.
///
/// The signature's parameter patterns are unified against the call's arguments,
/// which solves the class variables (`Tuple2 i i` vs `Tuple2 Int Int` → `i := Int`).
/// Each constraint is then discharged against the solved type: a concrete type
/// with no instance is a compile error, an unresolved variable defers. The
/// call's result is the signature's result type, so a caller learns the
/// concrete `Array i e`-style result the signature promises.
fn infer_constrained_apply(
    ctx: &mut Ctx,
    name: &str,
    sig: &crate::ast::TypeExpr,
    args: &[Expr],
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    let (param_tys, ret_ty, vars) = decl_sig_tys(ctx, sig)?;
    // No arity comparison with the definition here: that judgement is made ONCE
    // at the declaration ([`infer_decl_body`], which HAS the body to count
    // λ-parameters from), and a declaration whose body cannot be typed is
    // rejected before any call site exists. Repeating it here would need the
    // definition back, which is precisely what this path never takes.
    // Pin the result to the caller's expected type before the arguments infer,
    // so a result-directed method inside an argument resolves by the container
    // this call must produce (mirrors the plain function path).
    //
    // Arity comes FIRST: a surplus argument is the call's own arity error and
    // must be reported before any argument's typing, exactly as before the
    // application rule was shared.
    let what = format!("`{name}`");
    check_application_arity(param_tys.len(), args.len(), span, &what)?;
    pin_result_to_expected(ctx, &ret_ty, expected.as_ref(), span)?;

    // PARK M9: a bare named function reference (`f` in `ixmap b f a`) infers as
    // the EMPTY `Thunk([], [])` — a bare ref's arity resolves only when it is
    // applied — so a function-shaped constrained parameter (`i -> j`) reports an
    // opaque `Thunk … with Thunk …` mismatch. Name the parameter and point at the
    // missing annotation (or a lambda literal) instead of dumping thunk shapes.
    //
    // This is a call-site diagnostic, not part of the application rule, so it
    // stays here. It recognizes statically exactly the references that type as
    // the empty `Thunk([], [])`: a definition with λ-parameters (which
    // `infer_ref_inner` spells as the unapplied placeholder) or one whose scheme
    // is already the empty thunk, and which no local shadows.
    for (i, (a, pt)) in args.iter().zip(param_tys.iter()).enumerate() {
        if !matches!(pt, ValueTy::Thunk(..)) {
            continue;
        }
        let Expr::Ref(rname, _, _) = a else { continue };
        if ctx.locals.contains_key(rname) {
            continue;
        }
        // The λ-HEAD is the right question here: this arm warns about a bare
        // named reference whose PARAMETERS are unknown, which is a definition
        // with written λs and no signature.
        let unresolved_thunk = ctx.decls.get(rname).is_some_and(|s| s.lam_count > 0);
        if !unresolved_thunk {
            continue;
        }
        // The parameter NAME is diagnostic only, so it is recovered from the
        // body rather than kept in a registry: a definition's parameters ARE its
        // body's leading λ-nest (Haskell 2010 §4.4.3.1), and the signature's
        // arity says how many λs belong to the head.
        let pname = ctx
            .decls
            .get(name)
            .and_then(|sc| sc.body.as_ref())
            .and_then(|body| {
                crate::types::ty::peel_lambda_nest(sig.arg_count(), body)
                    .0
                    .get(i)
                    .map(|p| p.name.clone())
            })
            .unwrap_or_else(|| "<unnamed>".to_string());
        return Err(CompileError::Type {
            msg: format!(
                "`{name}` expects a function value for parameter `{pname}`; a bare \
                 named function reference types as an unresolved thunk here — \
                 annotate the parameter's type (or wrap the function in a lambda \
                 literal)"
            ),
            span: a.span(),
        });
    }
    let ret = ctx.subst.resolve_value(&ret_ty);
    let at = apply_args_curried(ctx, &param_tys, &ret, args, span, &what)?;
    let bindings: HashMap<String, ValueTy> = vars
        .iter()
        .map(|(k, v)| (k.clone(), ctx.subst.resolve_value(v)))
        .collect();
    discharge_def_constraints(&ctx.env, ctx.module, name, sig, &bindings, span)?;
    // RECORD WHAT WAS JUST DISCHARGED.
    //
    // A class-constrained DEFINITION states its context (`(!) :: Ix i => …`)
    // instead of dispatching a method, so its choice never reached
    // `dict_selections` — and `dicts::plan`, which builds dictionaries from
    // what is MENTIONED, therefore saw no `Ix` at all. Measured:
    // `(listArray …) ! (1, 0)` planned `Monad IO` and `Show Double` and nothing
    // else, so lowering had no `Ix` dictionary to hand the body of `inRange`,
    // and the body could not be typed.
    //
    // The instance is already proved here — `discharge_def_constraints` REFUSES
    // the program when it finds none — so this records a decision rather than
    // making one. A variable the call site did not solve names no instance and
    // records nothing, exactly as every dispatch arm does.
    for (class, var) in sig_constraints(sig) {
        let Some(bound) = bindings.get(var).map(|b| ctx.subst.resolve_value(b)) else {
            continue;
        };
        // DEFERRED, NOT JUDGED.
        //
        // At this point the class variable is bound to the call's shape but its
        // COMPONENTS are still open (`Ix (Tuple2 Var Var)`): the literals get
        // their type later, when the group closes and §4.3.4's defaulting runs.
        // Judging concreteness HERE discarded the record entirely — measured,
        // `(listArray …) ! (1, 0)` then planned no `Ix` at all.
        //
        // The variable ids are stable, so the DEMAND is kept by reference and
        // re-resolved where the substitution is final (see
        // [`Self::deferred_demands`]).
        ctx.deferred_demands.push((span, class.to_string(), bound));
    }
    // A class variable the call site did NOT solve is a constraint of THIS use
    // site, carried as a residual for the same stages that answer a method
    // call's class variable (Haskell 2010 §4.3.4). Without this the demand was
    // dropped, `i` kept only the literals' `Num`, and defaulting silently chose
    // `Integer` — accepting `mk (0, 9) 0.0`, which GHC rejects as ambiguous
    // even when a `ProbeIx Integer` instance exists (OD-50).
    //
    // A LITERAL's variable is exempt for the same reason stage 2 exempts one:
    // its conversion target is a kernel payload, not a dictionary.
    // Borrowed AHEAD of the loop: `class_of` reads the environment, and the loop
    // mutates `ctx.residual`, so a closure capturing `ctx` would hold a live
    // borrow across the mutation.
    let class_arities: std::collections::HashMap<String, usize> = ctx
        .env
        .class_entries_from(ctx.module)
        .into_iter()
        .map(|(n, c)| (n, c.arity))
        .collect();
    let arity = |class: &str| class_arities.get(class).copied().unwrap_or(0);
    for (class, var) in sig_constraints(sig) {
        let Some(bound) = vars.get(var) else {
            continue;
        };
        let ValueTy::Var(id) = ctx.subst.resolve_value(bound) else {
            continue;
        };
        if ctx.env.class_of_method(name, ctx.module).is_some() && arity(class) > 0 {
            // A constructor class's variable is an application HEAD
            // (`TyConVar`), not a `Var`; those never reach a residual.
            continue;
        }
        ctx.residual.push(Residual {
            class: class.clone(),
            var: id,
            span,
            literal: false,
            from: None,
        });
    }
    Ok(at)
}

/// Whether a call `name args…` must resolve to a DEFINITION rather than to a
/// class method of the same name.
///
/// A plain user definition shadows a class method outright (a user `eq`/`lt` is
/// a plain function). A class-CONSTRAINED definition that shares its name with
/// a method is DUAL: the FIRST argument's static type decides — an argument that
/// solves the method's class variable (`Tuple2 Int Int` for `Ix`) routes to the
/// method, anything else to the definition. Lowering applies the same predicate
/// to the same recovered type, so the passes cannot disagree.
///
/// The PRELUDE no longer contains such a name: `!` is the array accessor and
/// `index` the pure `Ix` method, one role each.
fn method_shadowed_by_decl(ctx: &mut Ctx, name: &str, args: &[Expr]) -> bool {
    // Inference only knows about locals; fragment captures are a lowering-only
    // concept, so lowering checks them separately.
    if ctx.locals.contains_key(name) {
        return true;
    }
    let constrained = ctx.env.is_constrained(name, ctx.module);
    if !constrained && !ctx.decls.contains_key(name) {
        return false;
    }
    if constrained && ctx.env.class_of_method(name, ctx.module).is_some() {
        if let Some(first) = args.first() {
            return !probe_first_arg_solves_class_var(ctx, name, first);
        }
    }
    // Untypeable or absent first arg: fall back to the definition (matches
    // lowering's routing).
    true
}

/// Recover the first argument's static value type for the dual-name routing,
/// then DISCARD the speculative inference: the substitution and the fresh
/// variable supply are rolled back, so the real argument inference starts from
/// the same state and cannot inherit a bogus binding from the probe.
///
/// Inside a constrained body the given constraint decides FIRST: if the body's
/// own witness satisfies the method's class-var pattern, the call is the
/// METHOD. That is what keeps `checkedOffset :: Ix i => …`'s `index b ix`
/// (the offset of an abstract index) on the METHOD path rather than being read
/// as any same-named definition in scope.
fn probe_first_arg_solves_class_var(ctx: &mut Ctx, name: &str, first: &Expr) -> bool {
    let saved_subst = ctx.subst.clone();
    let saved_next = ctx.next.get();
    let probed = infer_expr(ctx, first)
        .ok()
        .map(|t| ctx.subst.resolve_value(&t.vty));
    match &probed {
        Some(t) => ctx.rollback_probe(saved_subst, saved_next, ctx.residual.len(), &[t]),
        None => ctx.rollback_probe(saved_subst, saved_next, ctx.residual.len(), &[]),
    }
    match probed {
        Some(ty) => {
            given_routes_to_method(ctx, name, &ty)
                || first_arg_solves_class_var(&ctx.env, ctx.module, name, &ty)
        }
        None => false,
    }
}

/// Type an application of one of the PRELUDE's internal kernels
/// ([`crate::ast::Kernel`]).
///
/// This is the ONE typing rule for the kernels, reached from the
/// [`Expr::Kernel`](crate::ast::Expr::Kernel) node by inference and — for a
/// hand-built AST that still spells one as an application — by the name-based
/// fallback in [`infer_apply_impl`]. Both routes agree because both call here,
/// which is what the two copies of this rule previously could not guarantee.
///
/// None of the three is SHADOWABLE, and none needs to be: a kernel is not a
/// name in the language any more (see [`crate::ast::Expr::Kernel`] for why a
/// reserved spelling was not enough). The `Ratio` instance bodies are inlined
/// into their call sites, so a program's own `(%)` or `gcd` must never be able
/// to answer `a / b` or the Prelude's `gcd` — binding the operation at the node
/// makes that structural rather than a lookup order a later pass can undo.

/// [`infer_apply_impl`] WITH the callee reference's QUALIFIER.
fn infer_apply_impl_owned(
    ctx: &mut Ctx,
    name: &str,
    owner: crate::types::ty::ModuleId,
    args: &[Expr],
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    // ONE APPLICATION, ONE ARGUMENT (Haskell 2010 §4.3.3).
    //
    // A METHOD IS NOT A DIFFERENT SHAPE FROM ANY OTHER VALUE. `(+) 1.0` is the
    // same judgement as `f 1.0`: apply the callee's type to one argument and
    // yield what is left. This function used to look the method's DECLARED
    // arity up here, split the incoming list at it, and apply the remainder to
    // the RESULT — a path only methods had, which is exactly what a curried
    // language must not need.
    //
    // It is also where a real defect hid: the caller passed the WHOLE spine
    // (`flatten_apply`), so a method could be "completed" in one judgement while
    // an ordinary function was not, and the two disagreed about a nested call's
    // expected type. The parser already curries `f a b` into
    // `Apply(Apply(Ref f, a), b)`; `Expr::Apply` now dispatches ONE node at a
    // time, so this receives one argument and there is no remainder to split.
    //
    // `infer_apply_impl_scoped` applies exactly that one argument.
    infer_apply_impl_scoped(ctx, name, owner, args, span, expected)
}

/// [`infer_apply_impl_inner`] WITH the callee's QUALIFIER.
///
/// The module a name resolves in is a PARAMETER, not ambient state: an inlined
/// body's calls belong to the body's module (§5.5.2). MEASURED, and the reason
/// the `__`-prefix reservation existed: `builtin_decl(name, ctx.module)` was
/// asked with `ctx.module = Main` while typing the Prelude's `show`.
fn infer_apply_impl_scoped(
    ctx: &mut Ctx,
    name: &str,
    owner: crate::types::ty::ModuleId,
    args: &[Expr],
    span: Span,
    expected: Option<ValueTy>,
) -> Result<ArrowTy, CompileError> {
    let from = owner;
    // `runST :: (forall s. ST s a) -> a` and `runSTArray ::
    // forall i e. (forall s. ST s (STArray s i e)) -> Array i e` are ORDINARY
    // signatures in [`TypeEnv::builtin_sigs`]: their argument is a nested
    // `ValueTy::Forall`, so the expected-type hook skolemizes the region
    // variable and checks the argument under its body — no ST-specific
    // inference branch exists here.
    // Builtin functions with an ordinary signature registered in
    // `TypeEnv::builtin_sigs`: `write : Maybe a -> OutputStream a -> IO ()`,
    // `stdout : OutputStream String`. A leading `forall` quantifies the whole
    // signature (the polymorphic io-streams operations), so it is stripped here
    // and its binders instantiated once for the call, sharing the element type
    // between arguments and result. This runs BEFORE user
    // definitions/typeclass methods — so every `builtin_sigs` name (the STRef
    // and STArray effects included: `newSTRef`, `getBounds`, `getElems`, …) is a
    // PERMANENTLY RESERVED identifier that shadows a user definition of the same
    // name. Lowering reserves exactly the same set; the two must stay in step.
    // A LANGUAGE PRIMITIVE with a registered signature. The signature's
    // outermost `forall` prefix (and any implicit free lowercase variables)
    // is the call-site instantiation: one fresh meta per name, shared between
    // every parameter and the result. A `forall` NESTED inside the type (the
    // argument of `runST`/`runSTArray`) stays a `ValueTy::Forall` polytype and
    // is checked by the expected-type hook.
    if let Some(sig) = ctx.env.signature(name).cloned() {
        let mut sig_vars: HashMap<String, ValueTy> = HashMap::new();
        let mut cur = &sig;
        while let crate::ast::TypeExpr::TForall(bound, inner) = cur {
            for n in bound {
                sig_vars.entry(n.clone()).or_insert_with(|| ctx.fresh_vty());
            }
            cur = inner;
        }
        if let crate::ast::TypeExpr::TFunc(params, ret) = cur {
            let param_tys: Vec<ValueTy> = params
                .iter()
                .map(|p| instantiate_builtin_sig_vty_inner(ctx, p, &mut sig_vars))
                .collect::<Result<_, _>>()?;
            let ret_ty = instantiate_builtin_sig_vty_inner(ctx, ret, &mut sig_vars)?;
            let what = format!("`{name}`");
            return apply_args_curried(ctx, &param_tys, &ret_ty, args, span, &what);
        }
    }
    // Binary elementwise buffer ops (`atan2 y x`, `min a b`, `max a b`): each
    // operand may be a Buffer computation or a scalar constant (broadcast), so
    // type them as 2→1 over a fresh value type and let the lowering pin it.
    // `min` and `max` are NOT builtins: they are `Ord` METHODS (GHC 9.10.3:
    // `max :: Ord a => a -> a -> a`, measured as `max $fOrdDouble …`), so they
    // resolve through the class like any other method. They used to be
    // intercepted here as a monomorphic 2→1 builtin, which bypassed dispatch
    // entirely — measured: `max 1.0 2.0` produced ZERO dictionaries where GHC
    // passes `$fOrdDouble`.
    //
    // `atan2` stays: it is NOT an `Ord` member (GHC: `atan2 :: RealFloat a =>
    // a -> a -> a`) and this language has no `RealFloat` class yet, so its
    // buffer-only spelling is the one path it has.
    // `atan2` — a buffer algebra operation, typed as its DECLARED arrow.
    //
    // It used to be intercepted here as an n-ary check (`if args.len() != 2`),
    // which contradicts application being unary: `atan2 a b` is
    // `Apply(Apply(Ref atan2, a), b)`, so the first node supplies ONE argument
    // and must receive the remaining arrow, exactly as `min`/`max` do now that
    // they resolve through `Ord`.
    //
    // MEASURED before this: `atan2 (square …) (square …)` failed with
    // "`atan2` expects 2 arguments, got 1" — the arity check saw the first
    // node. `Ty::uniform(2, 1, s)` did not help either: it DISCARDS its arity
    // arguments and returns the bare `s`, so the call typed as a plain variable
    // with no arrow to apply.
    //
    // The buffer-only spelling stays (no `RealFloat` class exists yet), so the
    // arrow names `FixedBuffer Double` directly; the element-wise body is the
    // runtime's `ValueBufferBin`, which now goes through `rill-core`'s vector
    // layer like every other buffer arithmetic.
    if name == "atan2" {
        let buf = ValueTy::buffer_ty(&ctx.env, ValueTy::double_ty(&ctx.env));
        return Ok(ArrowTy::value(nest_thunk(&[buf.clone(), buf.clone()], buf)));
    }
    if name == "param" {
        return infer_param(&ctx.env, args, span);
    }
    // `error :: String -> a` (Haskell 2010 Prelude §9.1). Its result type is a
    // FRESH variable: it is bottom, so the call site's expectation decides it
    // and a use in `Ratio a`'s field position types just as one at `Double`
    // does. A non-`String` message is rejected here, before lowering. A USER
    // definition of the name shadows it (a Prelude name is a binding, not a
    // keyword), the same precedence every other builtin name follows.
    if name == "error" && !ctx.locals.contains_key(name) && !ctx.decls.contains_key(name) {
        if args.len() != 1 {
            return Err(CompileError::Type {
                msg: format!("`error` expects 1 argument, got {}", args.len()),
                span,
            });
        }
        let msg = infer_const_value(ctx, &args[0])?;
        if !ctx.subst.resolve_value(&msg).is_string_ty(&ctx.env) {
            return Err(CompileError::Type {
                msg: format!("`error` expects a String message, got {msg:?}"),
                span: args[0].span(),
            });
        }
        let ret = ctx.fresh_vty();
        return Ok(ArrowTy::value_channel(ret));
    }
    // Collection operations (value track): reserved names dispatched by the
    // interpreter's `ValueCallBuiltin`. They take precedence over user
    // definitions/builtins (mirrors lowering), so a collection op can never be
    // shadowed by a definition of the same name.
    match name {
        // `insert`, `lookup`, `member`, `empty_map` and `empty_set` are NOT
        // here: they belonged to `Map`/`Set`, which Haskell 2010 does not
        // declare (§6.3). They return as ordinary modules whose operations are
        // CLASS METHODS, so a name cannot again mean two operations.
        // A collection operation, applied or not.
        //
        // A PARTIAL application is legal and is what makes a primitive an
        // ordinary function: `map f` has type `[a] -> [b]`, `fold f` has type
        // `b -> [a] -> b`, and `g = map` is the operation itself. GHC measures
        // the same way — `g = map f` compiles and `-ddump-stg-final` shows
        // `g = \u [] map sat`.
        //
        // MEASURED before this: `map expects 2 argument(s), got 1`, so a
        // primitive could only be CALLED, never referenced. The arity comes from
        // [`crate::ir::ValueBuiltinOp::arity`] — the same table lowering uses —
        // so the two passes cannot disagree.
        // A DECLARED primitive answers its own SIGNATURE. `Compiler` states the
        // type of every `__`-prefixed primitive (`__add_int`,
        // `__from_integer_int`, `__eq_double`, …), so that declaration — not a
        // table here — is the authority (§4.3.2: the class environment is what
        // says which instances exist, and a primitive's type is its
        // declaration's).
        //
        // This arm comes FIRST because a compiler primitive declaration covers
        // BOTH the collection operations and the `__`-prefixed primitives (the
        // authority is the declared signature, not a name table), and only the
        // former have a shape `infer_collection_call` knows how to read.
        // Without this, a migrated primitive fell into that function's
        // catch-all and reported "unknown collection op".
        name if ctx.env.builtin_decl(name, from).is_some() => {
            // THE ARM ALREADY RESOLVED IN `from`; the reference must too, or the
            // gate and the lookup disagree. MEASURED: `Ord Double`'s
            // `(<) x y = __lt_double x y`, inlined into `Main`, passed the gate
            // (`builtin_decl(name, prelude)`) and then asked the SAME question
            // from `Main`, where `__lt_double` is not reachable — reported as
            // "unknown identifier `__lt_double`".
            let callee = infer_ref_owned(ctx, name, owner, span, None)?;
            if args.is_empty() {
                return Ok(callee);
            }
            let mut cur = callee;
            for a in args {
                let at = infer_expr(ctx, a)?;
                cur = apply_one(ctx, &cur, &at, name, a.span())?;
            }
            return Ok(cur);
        }
        _ => {}
    }
    // Data-type constructors take priority over builtins and user definitions:
    // ctor names (`Circle`, `Point`) are never builtins.
    //
    // The lookup is by CONSTRUCTOR first: `data R = Mk { x }` declares type `R`
    // and constructor `Mk`, so a program spells `Mk { … }` while the registry is
    // keyed by `R` (Haskell 2010 §4.1.2). Falling back to `data_types.get(name)`
    // alone made a differently-named constructor unresolvable, and the record
    // literal typed as a function.
    // "Is `name` itself a TYPE?" — not "does it have a shape". A CONSTRUCTOR has
    // its owner's shape (`data_of("False")` answers with `Bool`'s), so asking
    // `data_of` here made `False` reach the type arm and report
    // `cannot unify Bool with False`.
    let data_name: Option<String> = if ctx.is_declared_type(name) {
        // Any name the registry knows as a DATA type reaches its own arm
        // below, which distinguishes a product from a sum from an OPAQUE
        // handle (`data World;`) and gives each its own wording.
        Some(name.to_string())
    } else {
        // Only a RECORD constructor resolves this way. A positional sum
        // constructor (`Just`, `A`, `IP`) is handled by the sum path below,
        // which reads its POSITIONAL payload; routing it here made `Just x`
        // demand a record literal. The question is per CONSTRUCTOR: a sum's
        // siblings differ (`data R = A Int | B { y }`).
        ctx.env
            .type_of_ctor(name, ctx.module)
            .filter(|t| ctx.env.ctor_is_record(t, name, ctx.module))
    };
    // THE DECLARATION THAT OWNS THIS CONSTRUCTOR, not the one the READER's
    // scope selects for the TYPE name.
    //
    // `data_of("Maybe")` answers the reader's `Maybe` — for a program that wrote
    // `data Maybe = MyM Double` the answer is the PRELUDE's, whose first
    // constructor is `Nothing` with no fields. Applying `MyM` then took
    // `Nothing`'s empty field list and reported "`MyM` is applied to more
    // arguments than its type takes: `Maybe` is not a function".
    //
    // §5.5.2 makes a name denote ONE entity: the constructor `MyM` belongs to
    // the user's declaration, so the shape must be read from THERE. The owner is
    // what `resolve` already answers for the constructor in the CON space.
    let ctor_owner: Option<(String, crate::types::ty::ModuleId)> =
        ctx.env.constructor_owner_of(name, ctx.module);
    let data_name_owned: Option<String> = match &ctor_owner {
        Some((of, _)) => Some(of.clone()),
        None => data_name.clone(),
    };
    let ctor_owner_module = ctor_owner.as_ref().map(|(_, m)| *m);
    // FULLY QUALIFIED. `data_of(t, owner)` re-resolves the TYPE name inside the
    // owner's scope, which can answer a different entity than the one the
    // constructor belongs to; `data_of_owned` reads `(module, name)` directly,
    // which §5.5.2 makes the identity. MEASURED: with
    // `data Tuple2 = MyPair Double` in a program, the PRELUDE's own `(>>=)` for
    // `IO` matches on the tuple pair `(st, a)` — a `(,)` constructor of the
    // Prelude's `Tuple2` — and the re-resolving lookup reached the USER's
    // `Tuple2` instead, so the Prelude's own body failed to type with
    // `cannot unify value type Tuple2 with (State# World, a)`.
    if let Some(info) = data_name_owned
        .as_deref()
        .and_then(|t| match ctor_owner_module {
            Some(m) => ctx.env.data_of_owned(t, m),
            None => ctx.data_of(t),
        })
        .cloned()
    {
        match info {
            DataInfo::Data(ctors_all) => {
                // Whether the constructor the program SPELLS is a record. A sum's
                // constructors each carry their own field list (Haskell 2010
                // §4.1.2), so `data R = S | R { num }` must not treat `S` as a
                // record with one argument.
                let is_record_ctor = ctors_all
                    .iter()
                    .find(|c| c.name == *name)
                    .is_some_and(|c| c.fields.iter().any(|f| f.name.is_some()));
                // A product constructor's fields, in declaration order. The
                // record literal path below matches them by NAME; a positional
                // call path takes them by POSITION.
                // The constructor being APPLIED names its own field list — a
                // sum's constructors each carry one (Haskell 2010 §4.1.2), so
                // taking the FIRST constructor made `S | R { num }` answer with
                // `S`'s empty field list.
                let fields: Vec<(String, ValueTy, bool)> = ctors_all
                    .iter()
                    .find(|c| c.name == *name)
                    .or_else(|| ctors_all.first())
                    .map(|c| {
                        c.fields
                            .iter()
                            .map(|f| (f.name.clone().unwrap_or_default(), f.ty.clone(), f.strict))
                            .collect()
                    })
                    .unwrap_or_default();
                // Record constructor: `Point { x: 1.0, y: 2.0 }`. Only a
                // constructor the program ACTUALLY spells with `{ … }` reaches
                // this path; a nullary or positional sibling (`S`, `A 3`) of the
                // same type is handled by the sum path below, so `f S` must not
                // be mistaken for a record literal with one argument.
            }
            DataInfo::Opaque => {
                // An opaque type is nameable but has no constructor to apply.
                return Err(CompileError::Type {
                    msg: format!("opaque type `{name}` has no constructors"),
                    span,
                });
            }
        }
    }
    // Newtype constructor: `Hz 440.0` wraps its single argument in the wrapper.
    if let Some(wrapper) = ctx
        .env
        .newtype_of_ctor_from(name, ctx.module)
        .map(str::to_string)
    {
        let name = wrapper;
        if args.len() != 1 {
            return Err(CompileError::Type {
                msg: format!(
                    "newtype constructor `{name}` expects 1 argument, got {}",
                    args.len()
                ),
                span,
            });
        }
        // The newtype's declared FIELD type is the single argument's expected
        // type — the same rule a formal parameter follows, and a DECLARATION
        // rather than a guess. Without it `Hz 9223372036854775808` inferred the
        // literal on the `Int` track and then failed to unify against the
        // declared `Double` (an error where GHC accepts the program, since a
        // literal is `fromInteger`-polymorphic). A field that names no concrete
        // type supplies no expectation.
        // The declared field's parameters are PLACEHOLDER ids (`Var(1)`, `Var(2)`),
        // and that id space collides with LIVE inference variables. Used as the
        // argument's expected type they must be FRESH copies: passing them in
        // place pinned the wrapper's payload to whatever those ids already
        // meant, so `IO (\w -> …)` rejected an `IO ()` payload as `Double`.
        // THE DECLARATION THE READER'S SCOPE SELECTS, not the first module that
        // happens to declare the name. `newtype_field_vty` resolves through a
        // flat scan (module-id order = creation order), so with a user
        // `data Maybe = MyM Double` in the program it answered the PRELUDE's
        // `Maybe`, which is not a newtype at all, and `MyM 1.0` then reported
        // "`MyM` is applied to more arguments than its type takes: `Maybe` is not
        // a function".
        // THE FIELD IS RESOLVED IN THE MODULE THAT DECLARED THE WRAPPER.
        //
        // `ctx.module` is whoever is TYPING — MEASURED: the Prelude's own
        // `ST`/`IO` bodies are typed with `ctx.module` = the program's module,
        // so a `data Tuple2 = MyPair Double` there made this ask THAT scope for
        // `Tuple2` and answer arity 0. The wrapper's `NewtypeInfo.owner` is the
        // module whose text holds the declaration, which §5.5.2 makes the
        // identity of every name in it.
        let wrapper_owner = ctx
            .env
            .newtype_info(&name)
            .map(|i| i.owner)
            .filter(|o| *o != 0)
            .unwrap_or(ctx.module);
        let field_shape = ctx
            .env
            .newtype_field_vty_from(&name, &[], wrapper_owner)
            .unwrap_or_else(|| ValueTy::double_ty(&ctx.env));
        let mut field_bindings: HashMap<u32, ValueTy> = HashMap::new();
        let inner = freshen_placeholders(&field_shape, &mut field_bindings, &mut || {
            ValueTy::Var(ctx.bump())
        });
        let vt = infer_const_value_expected(ctx, &args[0], Some(&inner))?;
        unify_value(&ctx.env, &vt, &inner, &mut ctx.subst, args[0].span())?;
        // The constructor's RESULT is the wrapper applied to the argument types
        // its field determined: `Box 3.5` is `Box Double`, and a wrapper whose
        // field does not mention a parameter (`newtype N a = MkN Int`) leaves
        // that parameter free.
        // The CONCRETE side is the argument's inferred type, NOT the declared
        // field: passing the field (whose parameters are `Var(1)` placeholders)
        // read each parameter's slot back out as a PLACEHOLDER, and those ids
        // collide with live inference variables. `IO (\w -> …)` therefore
        // returned `IO` applied to a colliding var, which pinned the result type
        // to whatever that var had already been bound to — so `(>>=)` at `IO`
        // rejected every `IO Double -> IO ()` bind with `Unit vs Double`.
        let result_args = wrapper_args_from_field(&ctx.env, &name, &vt);
        return Ok(ArrowTy::value_channel(ValueTy::Con(
            ctx.env.intern(&name),
            ctx.env.tycon_owner_in(&name, ctx.module),
            result_args,
        )));
    }
    let ctor_sums = sum_types_with_ctor(ctx, name);
    if !ctor_sums.is_empty() {
        let (sum_name, owner_module) = if ctor_sums.len() == 1 {
            ctor_sums[0].clone()
        } else {
            return Err(CompileError::Type {
                msg: format!("ambiguous constructor `{name}` (declared in multiple sum types)"),
                span,
            });
        };
        // A constructor IS an ordinary curried function (Haskell 2010 §4.2.1):
        // `Just :: a -> Maybe a`, so the ARITY judgement belongs to the shared
        // application rule. Fewer arguments than the payload is a PARTIAL
        // application and yields the curried remainder (`g = Just`, `map Just`);
        // exactly the payload is the sum value; more is an error. The scheme's
        // payload placeholders are instantiated together with the result's type
        // parameters, so the argument binds the sum's parameter (`Just 5.0` is
        // `Maybe Double`, `Left 5.0` is `Either Double ?` — the match pin pads
        // the scrutinee to `arity`, so the arities must agree).
        let (params, ret) = sum_ctor_scheme_from(ctx, &sum_name, name, owner_module);
        let what = format!("constructor `{name}`");
        return apply_args_curried(ctx, &params, &ret, args, span, &what);
    }
    // Class method call: `show x` resolves at compile time to the instance
    // of the class declaring `show` for the concrete type of `x` (v1 requires
    // a concrete argument type — an unresolved variable cannot select an
    // instance). The instance's body is β-reduced in place of the call; its
    // inferred type is the method's return type (v1 drops the declared return
    // signature). User definitions shadow class methods, so this only fires
    // when no decl/local of that name exists.
    //
    // Resolution modes:
    //   - result-directed methods (`pure a`, `return x`, `mempty`): the class
    //     variable appears only in the RESULT, so the expected result type
    //     selects the instance.
    //   - arity-0 classes (`Show a`, `Monoid m`): the first non-nullary
    //     argument's concrete type NAME selects the instance; nullary args
    //     (`mempty`) resolve by the same name.
    //   - constructor classes (`Functor f`, arity ≥ 1): the class-var-applied
    //     argument selects the instance by constructor via `match_ctor_pattern`.
    if !method_shadowed_by_decl(ctx, name, args) {
        if let Some(class_name) = ctx.env.class_of_method(name, ctx.module) {
            // The class may be declared in a module this program does not
            // import (a user `class Show` colliding with the Prelude's): the
            // method is a declared name, so read its class at its OWNER rather
            // than through this module's scope, which folds the collision to
            // `None`.
            let class_info = ctx
                .env
                .class_owner_of(&class_name)
                .map(|(info, _)| info.clone())
                .expect("`class_of_method` names a declared class");
            let class_var = class_info.var.clone();
            let sig = class_info
                .methods
                .iter()
                .find(|(m, _)| m == name)
                .map(|(_, s)| s.clone());
            let sig = sig.as_ref().unwrap();
            // A GIVEN constraint is consulted FIRST (design §3.0): inside a
            // constrained body the class variable is ABSTRACT, so there is no
            // instance to select — the call is typed against the incoming
            // dictionary and its evidence recorded as `Dict(g)`.
            if let Some(given) = given_for_method_call(
                ctx,
                &class_name,
                &class_var,
                sig,
                args,
                expected.as_ref(),
                span,
            )? {
                let at = infer_method_under_given(ctx, &class_var, &given, sig, args, span)?;
                record_selection(
                    ctx,
                    span,
                    &class_name,
                    &ValueTy::Dict(ctx.env.intern(&given.class)),
                );
                return Ok(at);
            }
            // No GIVEN witness. If the body is under a declared context at all,
            // the call must still be one the context permits: an ABSTRACT
            // operand with no witness for its class is exactly what Haskell 2010
            // §4.1.3 forbids (`f :: a -> a -> Bool; f x y = x < y` → "add (Ord
            // a) to the context"). A concrete operand needs no witness — that is
            // an ordinary call-site dispatch (`length` on a real list, `(+)` on
            // `Double` inside a `Num a =>` body).
            //
            // The check is here rather than in `given_for_method_call` because
            // that function returns early when `ctx.given` is EMPTY, which is
            // precisely the `f :: a -> a -> Bool` case.
            {
                let arity = ctx
                    .class_of(class_name.as_str())
                    .map(|c| c.arity)
                    .unwrap_or(0);
                let selector = if arity == 0 {
                    class_var_selector_index(sig, &class_var, args.len(), |i| {
                        is_bare_nullary_method_ref(ctx, &args[i], &class_name)
                    })
                } else {
                    ctx.env.class_var_arg_index(sig, &class_var)
                };
                if let Some(i) = selector.filter(|i| *i < args.len()) {
                    // Only when the class variable actually OCCURS in that
                    // parameter pattern: `fromInteger : Integer -> a` names `a`
                    // in its RESULT, so its `Integer` operand says nothing about
                    // the class and must not be read as evidence.
                    let mentions =
                        crate::types::ty::class_var_param_indices(sig, &class_var).contains(&i);
                    if mentions {
                        // A PROBE, rolled back exactly as `try_dispatch` does:
                        // typing the operand again must not leave a second
                        // residual behind (that is what reported `Ambiguous type
                        // variable: a is constrained by Arrow`).
                        //
                        // A probe that FAILS is not a verdict either. The
                        // operand is re-typed later with the method's parameter
                        // as its expectation, which is enough for a
                        // result-directed call (`arr (\x -> …)` in `compose (arr
                        // f) (first k)`), so an error here only means "this probe
                        // learned nothing" — it must not abort the dispatch that
                        // supplies the expectation. Measured: `apply (second (arr
                        // (\x -> x + 1.0))) ((3.0, 4.0))`, accepted by GHC
                        // 9.10.3, was refused when this probe's error escaped
                        // through `?`.
                        let at = ctx.probe_expr_ty(&args[i], "argument").ok();
                        // The evidence is the SOLVED CLASS VARIABLE, not the
                        // argument's type. `pair : (i, i) -> Int` says the
                        // instance must exist for `i`; the argument is only the
                        // container the pattern `(i, i)` is matched against.
                        //
                        // MEASURED, and it rejected a program whose input type
                        // the signature states outright: `f i :: Int -> Int =
                        // pair ((i, i))` asked the registry for `T Tuple2` (the
                        // argument's head) where the question is `T Int` (what
                        // `i` is), found no such instance, and reported "no
                        // instance of `T` for type `Tuple2`". Nothing about the
                        // program is under-determined — GHC 9.10.3 compiles it
                        // and answers 1, its Core taking the dictionary straight
                        // from the signature (`pair $dT (x, x)`).
                        //
                        // When the class variable is NOT solvable from this
                        // selector (an abstract one under a context, `rangeSize
                        // ((0, 2))` before defaulting), the argument's own type
                        // is the fallback — that is the open case the two checks
                        // below already judge.
                        // NO VERDICT -> no check. The §4.1.3 restriction is a
                        // claim about a call the body really makes; a probe that
                        // cannot type the operand has learned nothing about it,
                        // and the operative typing below (against the method's
                        // parameter) is where a genuine failure is reported.
                        if let Some(at_ty) = at {
                            let cv_var = ctx.fresh_id();
                            let mut next = ctx.next.get();
                            let solved = ctx.env.class_var_solved_ty(
                                ctx.module,
                                sig,
                                &class_var,
                                &at_ty,
                                cv_var,
                                || {
                                    next += 1;
                                    ValueTy::Var(next)
                                },
                            );
                            let evidence = solved.unwrap_or_else(|| at_ty.clone());
                            // A STRUCTURALLY OPEN probe is not evidence: `rangeSize
                            // ((0, 2))` has a bounds pair whose COMPONENT type only
                            // the shared class variable names, so the pair's key is
                            // `Tuple2` with no arguments and no instance can match it
                            // yet. That is the ordinary mid-inference state (Haskell
                            // 2010 §4.3.4) and the residual below is what settles it
                            // (stages 2-3 default `i` to `Integer`, exactly as GHC
                            // does). Rejecting here reported "no instance of `Ix` for
                            // type `Tuple2`" for a pair of Ints.
                            //
                            // A BARE variable is different evidence and is still
                            // checked: `f :: a -> a -> Bool; f x y = x < y` has the
                            // signature's abstract `a` in the selector slot, and the
                            // witness check is exactly what reports the missing
                            // `Ord a` there.
                            let open_structure = matches!(
                                &evidence,
                                ValueTy::Con(_, _, args)
                                    if args.iter().any(|a| contains_unresolved(a, &ctx.subst))
                            );
                            if !open_structure {
                                require_context_witness(ctx, &class_name, &evidence, span)?;
                            }
                        }
                    }
                } else if args.is_empty() && expected.is_none() {
                    // A NULLARY method (`mempty`, `fromInteger` with no operand
                    // to inspect) has no selector argument: its evidence is the
                    // RESULT, which only the caller's expectation can fix.
                    // With neither, there is nothing to check here.
                }
            }
            // Argument count: a `TFunc` signature carries its argument list; a
            // bare class-var signature (`show: a`) takes exactly one selector
            // argument (the arity-0 instance binds it). A `TForall` binder
            // delegates to the inner type.
            let n_sig_args = sig.sig_arg_count();
            // Result-directed methods (`pure a`, `return x`): a function
            // signature whose arguments never mention the class variable — the
            // container comes only from the expected RESULT type. A bare
            // signature (`show: a`, `mempty: m`) is NOT result-directed: it
            // resolves by the selector argument (arity-0 class path) or as a
            // nullary arg.
            let result_directed = matches!(
                sig,
                crate::ast::TypeExpr::TFunc(args, _)
                    if !args.is_empty()
                        && args.iter().all(|a| !type_expr_mentions(a, &class_var))
            );
            if result_directed {
                // `pure a`, `return x`: the container `f a` / `m a` comes only
                // from the expected result type.
                //
                // With NO expectation the call is DEFERRED, not rejected: the
                // class variable stays LIVE and the demand is recorded, so a
                // stage-2/3 solve (or a later sibling) can settle it. This is
                // the same rule the bare-reference path applies — one mechanism,
                // not two — and it is what lets `arr` inside a larger expression
                // wait for the container its context supplies.
                let Some(exp) = expected else {
                    let cv_var = ctx.fresh_id();
                    ctx.residual.push(Residual {
                        class: class_name.clone(),
                        var: cv_var,
                        span,
                        literal: false,
                        from: None,
                    });
                    let subst = ClassVarSubst::Var(cv_var);
                    let mut it = (0..8)
                        .map(|_| ctx.fresh_vty())
                        .collect::<Vec<_>>()
                        .into_iter();
                    let (param_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &subst,
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    // A NULLARY method's value IS the container, with no arrow to
                    // apply — `signature_param_and_result_tys_conv` reports `None`
                    // for its result exactly then.
                    if ret.is_none() {
                        let value_ty = param_tys
                            .first()
                            .cloned()
                            .unwrap_or_else(|| ctx.fresh_vty());
                        return Ok(ArrowTy::value_channel(value_ty));
                    }
                    let ret_ty = ret.unwrap_or_else(|| ctx.fresh_vty());
                    let what = format!("method `{name}` of `{class_name}`");
                    return apply_args_curried(ctx, &param_tys, &ret_ty, args, span, &what);
                };
                // An expectation that is still a VARIABLE is not a failure: it
                // is the ordinary mid-inference state (Haskell 2010 §4.3.4).
                // `fromInteger 2 + 0.5` has ONE `a` shared by `(+)`, `Num a`
                // and `Fractional a`; GHC measures Core
                // `(+ @Double $fNumDouble (fromInteger @Double $fNumDouble
                // (IS 2#)) (D# 0.5##))` — the instance is chosen by DEFAULTING
                // at the group's close, not by a concrete type coming down.
                // Defer exactly like the `None` arm above: keep the class
                // variable live as the sibling's variable and let the residual
                // carry the demand to stages 2–3.
                let resolved_exp2 = ctx.subst.resolve_value(&exp);
                // OPEN means "still has an unsolved type variable ANYWHERE",
                // not "is a bare variable". `Ratio Var(1)` is a `Con` and must
                // not be treated as decided: no instance `Num (Ratio Var(1))`
                // can be selected, and choosing one here is what froze a guess
                // into the call site.
                //
                // The Report's rule for the unresolved case is the one already
                // implemented below: keep the class variable live, record the
                // residual, and let stage 3 DEFAULT it (§4.3.4) — the same
                // answer GHC measures for `fromInteger 2 + 0.5`, whose instance
                // is picked at the group's close rather than by a concrete type
                // coming down.
                let exp_is_open = matches!(
                    resolved_exp2,
                    ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)
                );
                let cv_var = ctx.fresh_id();
                if exp_is_open {
                    // A CONSTRAINT ON A PARTIALLY APPLIED CLASS VARIABLE IS
                    // STILL A CONSTRAINT.
                    //
                    // `return :: a -> m a` with an expectation of `m a` leaves
                    // the class variable as the HEAD of an application —
                    // `TyConApp(m, [a])`, not a bare `Var`. Recording only the
                    // bare form meant NO residual existed, so nothing carried
                    // the `Monad m` demand to the stage that solves `m`.
                    //
                    // MEASURED on `data Box m a = Box (a -> m a); probe = case
                    // (Box (\x -> return x)) of { Box k -> case k 3.0 of {
                    // Just v -> v; Nothing -> 0.0 } }`: the trace at this
                    // decision reads
                    //   resolved=TyConApp(3, [Var(4)]) head_var=Some(3)
                    // and the program ended with `dict_selections = []` and a
                    // lowering refusal, while inference itself answered
                    // `probe :: Double` — i.e. `m := Maybe` WAS derived by the
                    // later `case`, but no record told lowering so. GHC 9.10.3
                    // compiles the same program and its Core keeps
                    // `return $fMonadMaybe`.
                    //
                    // This mirrors the `None`-expectation arm below, which was
                    // already fixed for exactly the same reason (`arr :: (b ->
                    // c) -> a b c` leaves `a` as an application head).
                    let head_var = match &resolved_exp2 {
                        ValueTy::Var(id) | ValueTy::TyConVar(id) => Some(*id),
                        ValueTy::TyConApp(f, _) => Some(*f),
                        _ => None,
                    };
                    if let Some(id) = head_var {
                        ctx.residual.push(Residual {
                            class: class_name.clone(),
                            var: id,
                            span,
                            literal: false,
                            from: None,
                        });
                    }
                    let subst = match &resolved_exp2 {
                        ValueTy::Var(id) => ClassVarSubst::Var(*id),
                        _ => ClassVarSubst::Ty(resolved_exp2.clone()),
                    };
                    let mut it = (0..8)
                        .map(|_| ctx.fresh_vty())
                        .collect::<Vec<_>>()
                        .into_iter();
                    let (param_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &subst,
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    if ret.is_none() {
                        let value_ty = param_tys
                            .first()
                            .cloned()
                            .unwrap_or_else(|| ctx.fresh_vty());
                        let what = format!("method `{name}` of `{class_name}`");
                        return apply_args_curried(ctx, &param_tys, &value_ty, args, span, &what);
                    }
                    let ret_ty = ret.unwrap_or_else(|| ctx.fresh_vty());
                    let what = format!("method `{name}` of `{class_name}`");
                    return apply_args_curried(ctx, &param_tys, &ret_ty, args, span, &what);
                }
                let Some((ty_name, cv_subst)) = method_dispatch_key(
                    &ctx.env,
                    ctx.module,
                    &class_name,
                    &class_var,
                    sig,
                    // The DISPATCH type must be the RESOLVED one. `exp` is the
                    // expectation as it arrived, which is often a variable the
                    // substitution has since solved: passed raw, a
                    // `fromInteger` whose expectation is `Var(7) := Integer`
                    // reaches the selector as a bare variable, matches no
                    // instance, and reports "the expected type is not
                    // concrete" for a program GHC accepts.
                    &resolved_exp2,
                    cv_var,
                    || ValueTy::Var(ctx.bump()),
                ) else {
                    return Err(CompileError::Type {
                        msg: format!(
                            "cannot resolve method `{name}` of `{class_name}`: the expected type is not concrete"
                        ),
                        span,
                    });
                };
                // Constraint instance: bind head args from the expected
                // container's leading args (`Kleisli Maybe Double Double` + head
                // `Kleisli m` → `m := Maybe`) and discharge the constraints.
                bind_constraint_instance(ctx, &class_name, &ty_name, &exp, span)?;
                // The type checker SELECTED an instance here: record the
                // dictionary lowering must pass (design §3.0 point 3).
                record_selection(
                    ctx,
                    span,
                    &class_name,
                    &selection_evidence(&ctx.env, &cv_subst),
                );
                // A PRIMITIVE instance (a compiler kernel: `Num Int`,
                // `Num Double`, a buffer arithmetic instance, a structural
                // Eq/Ord) has no source body. Its dictionary entry is the
                // kernel, selected by (class, type, method) at lowering, so
                // inference only needs the method's SIGNATURE, which the class
                // already declares.
                let is_primitive = ctx
                    .env
                    .instance_of(class_name.as_str(), ty_name.as_str(), ctx.module)
                    .map(|i| i.primitive)
                    .unwrap_or(false);
                if is_primitive {
                    // RECORD THE SELECTION, like every other dispatch arm does.
                    // A kernel-backed method has no source body, but its
                    // DICTIONARY entry is still a decision the type checker made
                    // at this call site (`Num Double` for `1.0 + 2.0`), and
                    // lowering must be able to read it rather than re-derive it.
                    // MEASURED before this line: a program with `+`, `show_double`
                    // and `length` recorded exactly ONE selection (the `Monad`),
                    // because this arm returned without writing — which is why
                    // lowering had to keep five separate re-derivation paths.
                    record_selection(
                        ctx,
                        span,
                        &class_name,
                        &selection_evidence(&ctx.env, &cv_subst),
                    );
                    // A kernel-backed method: its type IS the class signature
                    // with the class variable solved to the dispatch type. The
                    // arguments are unified against the parameter types so a
                    // call like `(+) 1.0 2.0` solves `a := Double`, and the
                    // arity/currying judgement is the shared one (Haskell 2010
                    // §4.3.3) — so `fromInteger 1 2` is the arity error GHC
                    // reports ("No instance for `Num (t0 -> t1)`") instead of
                    // silently typechecking as `Integer`.
                    let mut fresh_ids: Vec<ValueTy> = Vec::new();
                    for _ in 0..8 {
                        fresh_ids.push(ctx.fresh_vty());
                    }
                    let mut it = fresh_ids.into_iter();
                    let (sig_param_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    let ret_ty = ret.unwrap_or_else(|| ctx.fresh_vty());
                    let what = format!("method `{name}` of `{class_name}`");
                    return apply_args_curried(ctx, &sig_param_tys, &ret_ty, args, span, &what);
                }
                let (_, params, body) = match ctx.env.resolve_method(
                    name,
                    ty_name.as_str(),
                    ctx.module,
                ) {
                    Some(r) => r,
                    None => match ctx.env.class_default(&class_name, name, ctx.module) {
                        Some((params, body)) => (class_name.clone(), params, body),
                        None => {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "no instance of `{class_name}` for type `{ty_name}` and no default for `{name}`"
                                ),
                                span,
                            });
                        }
                    },
                };
                // Each argument is typed AGAINST its parameter type. Typing it
                // bare and unifying afterwards does NOT bind the class variable:
                // the bare pass instantiates a definition's scheme at a FRESH
                // variable, so the later unify compares two unrelated variables
                // and the original one stays unresolved (`h + 2.5` left `h` at
                // `Var` while `2.5` was `Double` — two answers for `(+)`'s one
                // `a`). Threading the parameter in makes them the same variable
                // from the start. The arguments are typed BEFORE the params are
                // bound: an argument is a caller expression, so a param sharing a
                // name with a caller-local must not capture it (`return x` inside
                // `\x -> return (f x)`).
                let param_tys = signature_param_tys(ctx, &class_var, &cv_subst, sig);
                let mut arg_vtys: Vec<ValueTy> = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    match param_tys.get(i).cloned() {
                        Some(e) => arg_vtys.push(infer_method_value_vty_expected(
                            ctx,
                            a,
                            "argument",
                            Some(e),
                        )?),
                        None => arg_vtys.push(infer_method_value_vty(ctx, a, "argument")?),
                    }
                }
                // The value type each argument ACTUALLY has may be narrower than
                // its declared parameter (`return ()`): the body needs the
                // argument's type, not the parameter's, so unify the two through
                // the instance's own parameter binding before inlining.
                for (i, (a, av)) in args.iter().zip(arg_vtys.iter()).enumerate() {
                    if let Some(pt) = param_tys.get(i) {
                        unify_value(&ctx.env, av, pt, &mut ctx.subst, a.span())?;
                    }
                }
                let body_vty = inline_instance_body(
                    ctx,
                    InlineCall {
                        class_name: &class_name,
                        ty_name: &ty_name,
                        container: Some(&exp),
                        method: name,
                        class_var: &class_var,
                        // The class variable stands for the instance HEAD
                        // APPLIED to the arguments that head BINDS
                        // (`instance Arrow (Kleisli m)` → `a := Kleisli m`), so
                        // the body's `a b c` becomes `Kleisli m b c`. Spelling
                        // the bare head dropped those arguments: `arr`'s body
                        // (`Kleisli (\x -> return (f x))`) then learned nothing
                        // about `m`, and `return` reported "the expected type is
                        // not concrete". `exp` — the container that SELECTED this
                        // instance — carries them (`Kleisli Var Var Var`).
                        cv_subst: ClassVarSubst::Ty({
                            let lead: Vec<ValueTy> = match &exp {
                                ValueTy::Con(_, _, a) => {
                                    let n = ctx
                                        .env
                                        .instance_of(&class_name, &ty_name, ctx.module)
                                        .map(|i| i.head_args.len())
                                        .unwrap_or(0);
                                    a.iter().take(n).cloned().collect()
                                }
                                _ => Vec::new(),
                            };
                            ValueTy::Con(
                                ctx.env.intern(&ty_name),
                                ctx.env.tycon_owner_in(&ty_name, ctx.module),
                                lead,
                            )
                        }),
                        sig,
                        body: &body,
                        params: &params,
                        arg_vtys: &arg_vtys,
                        param_bindings: ParamBindings::Signature,
                        body_expected: Some(exp.clone()),
                        span,
                    },
                )?;
                return Ok(ArrowTy::value_channel(body_vty));
            }
            if class_info.arity == 0 {
                // A PRIMITIVE method is curried like any function: fewer
                // arguments than the signature declares is PARTIAL APPLICATION
                // and yields the remaining function (Haskell 2010 §4.3.3), not
                // an error. The arity check applies only to methods whose
                // instance body must be inlined.
                let primitive = expected
                    .as_ref()
                    .and_then(|exp| method_value_dispatch_env(&ctx.env, exp))
                    .map(|(ty, _)| {
                        ctx.env
                            .instance_of(class_name.as_str(), ty.as_str(), ctx.module)
                            .map(|i| i.primitive)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if args.len() < n_sig_args {
                    // Partial application: type the supplied arguments against
                    // the leading parameters and return the curried remainder.
                    let class_var = class_info.var.clone();
                    // A live variable with a recorded demand (see the note in
                    // `infer_ref_inner`): the sentinel was a type no context
                    // could take.
                    let cv_var = ctx.fresh_id();
                    ctx.residual.push(Residual {
                        class: class_name.clone(),
                        var: cv_var,
                        span,
                        literal: false,
                        from: None,
                    });
                    let mut fresh_ids: Vec<ValueTy> = Vec::new();
                    for _ in 0..8 {
                        fresh_ids.push(ctx.fresh_vty());
                    }
                    let mut it = fresh_ids.into_iter();
                    let (param_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &ClassVarSubst::Var(cv_var),
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    let ret_ty = ret.unwrap_or_else(|| ctx.fresh_vty());
                    // The remainder's RESULT carries the class variable: when
                    // the caller supplies an expectation (`h :: Int -> Int`),
                    // unifying with it solves `a` right here — GHC accepts such
                    // a partial application for exactly that reason, and leaving
                    // the variable free made the residual ambiguous
                    // (`C a`, `Num a`) and REJECTED a program GHC takes.
                    let ret_expected = expected.clone().map(|e| match e {
                        ValueTy::Thunk(_, ret) => ret.as_ref().clone(),
                        other => other,
                    });
                    if let Some(exp) = ret_expected {
                        let expected_ret = ret_ty.clone();
                        let _ = unify_value(&ctx.env, &expected_ret, &exp, &mut ctx.subst, span);
                    }
                    let what = format!("method `{name}` of `{class_name}`");
                    return apply_args_curried(ctx, &param_tys, &ret_ty, args, span, &what);
                }
                let _ = primitive;
                // Selector: the argument whose signature type mentions the class
                // variable AND which is not a bare nullary method ref — both
                // criteria must agree, because the same argument's concrete type
                // solves the class variable (`pick: Bool -> Tuple2 a a -> Double`
                // selects on the `Tuple2`, `mappend mempty xs` on `xs`).
                let Some(selector_idx) =
                    class_var_selector_index(sig, &class_var, args.len(), |i| {
                        is_bare_nullary_method_ref(ctx, &args[i], &class_name)
                    })
                else {
                    return Err(CompileError::Type {
                        msg: format!(
                            "cannot resolve method `{name}` of `{class_name}`: no argument can select the instance (every class-var argument is a nullary method reference)"
                        ),
                        span,
                    });
                };
                // Every operand shares the class variable (`(+) :: a -> a ->
                // a`, `(<) :: a -> a -> Bool`), so the instance is solved by
                // ANY concrete operand — not only by the signature's selector
                // position. `?gain > 0.5` has an unresolved actor parameter in
                // the selector slot and a `Double` literal beside it; Haskell
                // unifies the two and selects `Ord Double`.
                // A NON-selector operand's own typing failure is not this
                // dispatch's to report: the argument is typed again against the
                // method's parameter type below, where the diagnostic names the
                // method. The SELECTOR's is (`show (sin 1.0)` must report the
                // `sin` error, not "the argument type is not concrete").
                let try_dispatch =
                    |ctx: &mut Ctx,
                     arg: &Expr|
                     -> Result<Option<(String, ClassVarSubst)>, CompileError> {
                        let cv_var = ctx.fresh_id();
                        // A PROBE, not a decision: it answers "does this
                        // operand's type name an instance?" and nothing more.
                        // The OPERATIVE typing is `apply_args_curried`, against
                        // the method's parameter type.
                        //
                        // Leaving the probe's effects behind makes the operand
                        // be typed TWICE, and each typing instantiates `h :: Num
                        // b => b` at a FRESH variable. Only one of the two is
                        // under the method's `a`, so the other never receives a
                        // constraint: it stays ambiguous, stage 3 defaults it,
                        // and it then OVERWRITES the correct selection — measured
                        // `h + 2.5` recorded `Num@h = Double` from stage 2 and
                        // `Num@h = Integer` from the default for the same span.
                        // Rolling the probe back makes the later, real typing the
                        // only one that writes.
                        // ONE probe, answering in the substitution it built
                        // (see `probe_expr_ty`). The OPERATIVE typing is still
                        // `apply_args_curried`, against the method's parameter.
                        let vty = ctx.probe_expr_ty(arg, "argument")?;
                        Ok(method_dispatch_key(
                            &ctx.env,
                            ctx.module,
                            &class_name,
                            &class_var,
                            sig,
                            &vty,
                            cv_var,
                            || ValueTy::Var(ctx.bump()),
                        ))
                    };
                // An integer LITERAL is `fromInteger`-polymorphic (Haskell 2010
                // §6.4.1): its own static type is the DEFAULT (`Int`), not
                // evidence for what the shared class variable is. Every operand
                // of `(==) :: a -> a -> Bool` is the same `a`, so in
                // `isZero x = 0 == x` with `x : Integer` the literal takes
                // `Integer` from `x`. Selecting the instance from the literal
                // itself selected `Eq Int`, and the two operands then disagreed
                // — the comparison silently became a cross-kind one.
                //
                // The literal is a FALLBACK, not an exclusion: with no other
                // operand naming an instance (`f x = x == 0`, `x` unconstrained)
                // the literal's default is still the only evidence there is.
                let selector_is_literal = matches!(
                    args[selector_idx],
                    Expr::NumericLit(crate::ast::NumericLit::Integer(_), _)
                );
                // The selector's OWN static type, measured with the probe's
                // effects rolled back. It is the "container" an arity-0 instance
                // may still have: `instance Mono (List a)` is a NULLARY class
                // variable whose head is `List a`, so `a` must be bound even
                // though the class has no applied variable.
                let selector_ty = ctx.probe_expr_ty(&args[selector_idx], "argument")?;
                let selector_dispatch = try_dispatch(ctx, &args[selector_idx])?;
                // The literal's dispatch is a FALLBACK, kept for the case where
                // no other operand names an instance.
                let mut dispatch = if selector_is_literal {
                    None
                } else {
                    selector_dispatch.clone()
                };
                if dispatch.is_none() {
                    for (i, a) in args.iter().enumerate() {
                        if i == selector_idx {
                            continue;
                        }
                        if let Some(d) = try_dispatch(ctx, a).unwrap_or(None) {
                            dispatch = Some(d);
                            break;
                        }
                    }
                }
                if dispatch.is_none() && selector_is_literal {
                    dispatch = selector_dispatch;
                }
                // No instance yet: DEFER, do not fail.
                //
                // This is the boundary the three stages exist for. When the
                // operands' class variable is still an unresolved type variable
                // there is no instance to select and no unified type to
                // contradict — the variable is simply AMBIGUOUS, and the Report
                // resolves an ambiguous numeric variable by defaulting it at the
                // enclosing binding's close (§4.3.4). Failing here is what made
                // `1 == 1.0` and `f x = x == 0` unreachable: the instance search
                // was asked a question only defaulting could answer.
                //
                // The deferral records the constraint in the residual store — so
                // stage 2 can report a genuinely missing instance and stage 3 can
                // default an ambiguous variable — and gives the call the
                // signature's own type with the class variable left ABSTRACT.
                // That abstract form is also the GIVEN witness's type, which is
                // why one deferral serves the concrete-unknown and the
                // constrained-body cases alike.
                // A dispatch key can name a HEAD with no registered instance:
                // `method_dispatch_key` falls back to the selector's
                // constructor name (`Tuple2`), which is right for a structurally
                // derived instance (`Eq Array`) and WRONG for a class whose
                // instances are keyed by the full type (`Ix (Tuple2 Int Int)`).
                // Such a key is not an instance, it is an unsolved class
                // variable, so it defers like one — reporting "no instance of
                // `Ix` for type `Tuple2`" for `range (0, 1)` would name a type the
                // program never wrote.
                let dispatch = dispatch.filter(|(ty_name, cv_subst)| {
                    let registered = ctx
                        .env
                        .instance_of(class_name.as_str(), ty_name.as_str(), ctx.module)
                        .is_some();
                    if registered {
                        return true;
                    }
                    // Unregistered, but the class variable IS concrete: that is
                    // a genuine stage-2 failure and stays with the resolver,
                    // which reports it.
                    !matches!(
                        selection_evidence(&ctx.env, cv_subst),
                        ValueTy::Con(_, _, _)
                    ) || !cv_subst_is_head_only(cv_subst, ty_name)
                });
                // THE INSTANCE'S CONTEXT OBLIGES THE CALLER (§4.3.2), and those
                // demands are what make its type arguments recoverable — see
                // [`raise_context_demands`]. Raised HERE, where the instance is
                // confirmed registered, so a deferred or rejected dispatch
                // states nothing.
                if let Some((ty_name, cv_subst)) = dispatch.as_ref() {
                    if let Some(inst) = ctx
                        .env
                        .instance_of(class_name.as_str(), ty_name.as_str(), ctx.module)
                        .cloned()
                    {
                        let evidence = selection_evidence(&ctx.env, cv_subst);
                        raise_context_demands(ctx, &inst, Some(&evidence), span);
                    }
                }
                let Some((ty_name, cv_subst)) = dispatch else {
                    let cv_subst = ClassVarSubst::Var(ctx.fresh_id());
                    let abstract_var = match cv_subst {
                        ClassVarSubst::Var(v) => ValueTy::Var(v),
                        _ => unreachable!("a fresh abstract class variable"),
                    };
                    let (param_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || ValueTy::Var(ctx.bump()),
                    );
                    let ret = ret.unwrap_or_else(|| ctx.fresh_vty());
                    let what = format!("method `{name}` of `{class_name}`");
                    // Unifying every operand with the (abstract) class variable
                    // is what makes a MIXED pair a stage-1 error here instead of
                    // a silent cross-kind comparison.
                    let at = apply_args_curried(ctx, &param_tys, &ret, args, span, &what)?;
                    // Record the ambiguity for stages 2 and 3. The CLASS variable
                    // is what these stages resolve — `apply_args_curried` unified
                    // it with the operands, so its resolved id IS the shared
                    // operand variable. Nothing else is recorded: a parameter's
                    // OTHER free variables are not constrained by this class
                    // (`Array i e` under `Ix` constrains `i`, never `e`), and
                    // recording them would demand an instance for a type the
                    // class says nothing about.
                    // The call's RESULT is `a` (for `(+)`, `a -> a -> a`), so an
                    // expectation on the whole expression is a constraint on the
                    // operands' shared variable. Unifying it here is what makes
                    // `show_double (h + 2.5)` decide `Double`: GHC 9.10.3 measures
                    // that program as `3.5`, with `h :: Num b => b` instantiated
                    // at `Double` — the same variable the literal constrains.
                    // Without this the variable stayed unresolved, lowering had
                    // no instance to select, and it refused `h`.
                    if let Some(exp) = expected.as_ref() {
                        unify_value(&ctx.env, &at.vty, exp, &mut ctx.subst, span)?;
                    }
                    // The class variable may ALREADY be CONCRETE by now: an
                    // expectation on the whole call fixes it before stage 2
                    // ever sees a residual (`x :: Double; x = quot 7 2` unifies
                    // the call's `a` with `Double` right here). Pushing only a
                    // variable left that demand unchecked — no residual, no
                    // stage 2, no question asked — which is how a call needing
                    // `Integral Double` compiled at all (OD-55). The two states
                    // want the two halves of the one judgement: a variable is
                    // stage 3's business, a concrete type is the registry's.
                    let resolved_cv = ctx.subst.resolve_value(&abstract_var);
                    match resolved_cv {
                        ValueTy::Var(id) => {
                            // The demand came from INSIDE this body, so the
                            // definition is what a diagnostic can name — there
                            // is no reference to point at. GHC says it the same
                            // way: `Ambiguous type variable 'i0' arising from a
                            // use of 'at'` for `at a i = a ! i`.
                            let from = ctx.current_def.last().cloned();
                            ctx.residual.push(Residual {
                                class: class_name.clone(),
                                var: id,
                                // A METHOD call's constraint, not a literal's.
                                literal: false,
                                span,
                                from,
                            })
                        }
                        concrete
                            if !matches!(concrete, ValueTy::Dict(_))
                                && !contains_unresolved(&concrete, &ctx.subst) =>
                        {
                            require_context_witness(ctx, &class_name, &concrete, span)?;
                            // THE SELECTION WAS MADE HERE, so RECORD IT.
                            //
                            // This branch exists for a call whose operands were
                            // still open when the probes ran, so no dispatch key
                            // could be built — and `apply_args_curried` then
                            // unified the class variable with the call's
                            // EXPECTATION, which is where the instance came
                            // from. The result is a concrete type, checked
                            // against the registry just above: that IS the
                            // type checker's choice, and it must reach
                            // `dict_selections`.
                            //
                            // MEASURED as the reason
                            // `(numerator ((% 2) 3) - numerator ((2 %) 3)) ::
                            // Integer` recorded no `Num` selection at all: the
                            // probes answered `Var(8)`/`Var(10)`, no dispatch
                            // key existed, and this branch resolved the class
                            // variable to `Integer` and then returned. Lowering
                            // had nothing to read and refused the call — while
                            // GHC 9.10.3 compiles the same program (measured:
                            // `probe :: Integer`, and with -Wtype-defaults NO
                            // defaulting warning, so the answer comes from the
                            // annotation's unification, not from §4.3.4).
                            record_selection(ctx, span, &class_name, &concrete);
                        }
                        _ => {}
                    }
                    return Ok(at);
                };
                // The type checker SELECTED an instance here: record the
                // dictionary lowering must pass (design §3.0 point 3).
                record_selection(
                    ctx,
                    span,
                    &class_name,
                    &selection_evidence(&ctx.env, &cv_subst),
                );
                // Primitive instances (compiler kernels) have no source body:
                // the dictionary entry is the kernel, selected at lowering, so
                // inference needs only the method signature.
                let is_primitive = ctx
                    .env
                    .instance_of(class_name.as_str(), ty_name.as_str(), ctx.module)
                    .map(|i| i.primitive)
                    .unwrap_or(false);
                if is_primitive {
                    let mut fresh_ids: Vec<ValueTy> = Vec::new();
                    for _ in 0..8 {
                        fresh_ids.push(ctx.fresh_vty());
                    }
                    let mut it = fresh_ids.into_iter();
                    let (param_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                    );
                    // A FULL application yields the signature's RESULT; fewer
                    // arguments than parameters is a partial application and
                    // keeps the curried remainder (Haskell 2010 §4.3.3). This is
                    // what makes `1.0 + 2.0 : Double` and `(+) 1.0 : Double ->
                    // Double`, and it is the type the enclosing expression
                    // unifies against (`f (n + 1.0)` checks `Double`, not the
                    // whole remaining signature).
                    let ret = ret.unwrap_or_else(|| ctx.fresh_vty());
                    let what = format!("method `{name}` of `{class_name}`");
                    let at = apply_args_curried(ctx, &param_tys, &ret, args, span, &what)?;
                    // The call's RESULT is its class variable (`(+), (*), (==)`
                    // all return `a`), so an expectation on the whole expression
                    // constrains that SAME variable — and therefore every
                    // operand. Unifying here is what makes
                    // `show_double (h + 2.5)` decide `Double`: GHC 9.10.3
                    // measures it as `3.5` with `h :: Num b => b` instantiated at
                    // `Double`. Without it `h` stayed a fresh variable while
                    // `2.5` became `Double` — two answers for one `a` — and
                    // lowering had no instance to select.
                    if let Some(exp) = expected.as_ref() {
                        unify_value(&ctx.env, &at.vty, exp, &mut ctx.subst, span)?;
                    }
                    return Ok(at);
                }
                let (_, params, body) = match ctx.env.resolve_method(
                    name,
                    ty_name.as_str(),
                    ctx.module,
                ) {
                    Some(r) => r,
                    None => match ctx.env.class_default(&class_name, name, ctx.module) {
                        Some((params, body)) => (class_name.clone(), params, body),
                        None => {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "no instance of `{class_name}` for type `{ty_name}` and no default for `{name}`"
                                ),
                                span,
                            });
                        }
                    },
                };
                let param_tys = signature_param_tys(ctx, &class_var, &cv_subst, sig);
                // Infer every argument BEFORE the method's params are bound: an
                // argument is a caller expression, so a param that shares a name
                // with a caller-local must not capture it.
                let mut param_bind: Vec<ValueTy> = Vec::with_capacity(params.len());
                for (i, _p) in params.iter().enumerate() {
                    let pt = if i == selector_idx
                        || !is_bare_nullary_method_ref(ctx, &args[i], &class_name)
                    {
                        infer_method_value_vty(ctx, &args[i], "argument")?
                    } else {
                        // Nullary arg (`mempty`): inline ITS instance body with
                        // the signature's param type as expected so it unifies
                        // (`list` -> `List ?a`).
                        let arg_name = match &args[i] {
                            Expr::Ref(n, _, _) => n.as_str(),
                            _ => unreachable!("nullary arg must be a Ref"),
                        };
                        let (_, _, nbody) = ctx
                            .env
                            .resolve_method(arg_name, ty_name.as_str(), ctx.module)
                            .unwrap();
                        let expected = param_tys
                            .get(i)
                            .cloned()
                            .unwrap_or(ValueTy::double_ty(&ctx.env));
                        infer_method_value_vty_expected(ctx, &nbody, "argument", Some(expected))?
                    };
                    param_bind.push(pt);
                }
                // The method's DECLARED RESULT is the body's expected type:
                // `index : Tuple2 a a -> a -> Int` makes `fromInteger (...)` in the
                // body's tail a `Num Int` application instead of a result-directed
                // call with no expected type.
                let body_expected = {
                    let (_p_tys, ret) = signature_param_and_result_tys_conv(
                        &ctx.env,
                        ctx.module,
                        &class_var,
                        &cv_subst,
                        sig,
                        || ValueTy::Var(ctx.bump()),
                    );
                    ret
                };
                let container_for_head = match &cv_subst {
                    ClassVarSubst::Ty(t) => ctx.subst.resolve_value(t),
                    _ => selector_ty.clone(),
                };
                let body_vty = inline_instance_body(
                    ctx,
                    InlineCall {
                        class_name: &class_name,
                        ty_name: &ty_name,
                        // An arity-0 instance is keyed by the FULL selector
                        // type, but its head may still be APPLIED
                        // (`instance Mono (List a)`: nullary class variable, head
                        // `List a`, `head_args = ["a"]`). Passing the selector
                        // type lets the shared inline bind those arguments — a
                        // `None` here lost them.
                        container: Some(&container_for_head),
                        method: name,
                        class_var: &class_var,
                        cv_subst,
                        sig,
                        body: &body,
                        params: &params,
                        arg_vtys: &param_bind,
                        param_bindings: ParamBindings::Arguments,
                        body_expected,
                        span,
                    },
                )?;
                return Ok(ArrowTy::value_channel(body_vty));
            }
            // Constructor class (arity ≥ 1): the class-var-applied argument's
            // concrete type selects the instance by constructor. Infer every
            // argument's value type, match the class-var pattern against the
            // container, then bind all method params to the call-site types.
            let container_idx = ctx
                .env
                .class_var_arg_index(sig, &class_var)
                .ok_or_else(|| CompileError::Type {
                    msg: format!(
                        "method `{name}` of `{class_name}` has no class-var-applied argument"
                    ),
                    span,
                })?;
            if args.len() < n_sig_args {
                // A constructor-class method is an ordinary curried function
                // value like any other (Haskell 2010 §4.3.3): `fmap (+ 1.0)`
                // supplies the function and leaves the container, so the call
                // is a PARTIAL application and its type is the curried
                // remainder — GHC types `g = fmap (+1)` as
                // `Functor f => f Integer -> f Integer` and `g (Just 1)` is
                // `Just 2`. The instance is NOT selected here, because the
                // argument that would select it (the class-var-applied
                // container) is exactly the missing one; making the class
                // variable a live unification variable leaves the call site
                // that eventually supplies the container to solve it. This is
                // the same shape the bare method reference produces
                // (`infer_ref_expected`), and the same shared rule decides the
                // arity, so a partial application and a bare reference can
                // never disagree about the remainder.
                let cv_var = ctx.fresh_id();
                ctx.residual.push(Residual {
                    class: class_name.clone(),
                    var: cv_var,
                    span,
                    literal: false,
                    from: None,
                });
                let mut fresh_ids: Vec<ValueTy> = Vec::new();
                for _ in 0..8 {
                    fresh_ids.push(ctx.fresh_vty());
                }
                let mut it = fresh_ids.into_iter();
                let (param_tys, ret) = signature_param_and_result_tys_conv(
                    &ctx.env,
                    ctx.module,
                    &class_var,
                    &ClassVarSubst::Var(cv_var),
                    sig,
                    || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                );
                let ret_ty = ret.unwrap_or_else(|| ctx.fresh_vty());
                let what = format!("method `{name}` of `{class_name}`");
                return apply_args_curried(ctx, &param_tys, &ret_ty, args, span, &what);
            }
            // Phase 1: infer the container argument and resolve the constructor.
            // The container arg may itself be a result-directed method call
            // (`arr f` in `compose (arr f) (arr g)`) that needs an expected
            // type to resolve. When the enclosing expression expects a concrete
            // container (`Data("Kleisli", [..])` threaded from a field
            // projection / match), derive the container arg's expected type
            // from it: the instance head's args (`m`) from the expected's
            // leading args, the remaining class-var slots freshened.
            let class_info_for_container = ctx.class_of(&class_name).cloned();
            let container_expected: Option<ValueTy> = match &expected {
                Some(ValueTy::Con(c, _, args)) => {
                    let inst = ctx
                        .env
                        .instance_of(&class_name, &c.as_str(&ctx.env), ctx.module);
                    match inst {
                        Some(i) => {
                            let head_len = i.head_args.len();
                            let mut cargs: Vec<ValueTy> =
                                args.iter().take(head_len).cloned().collect();
                            let arity = class_info_for_container
                                .as_ref()
                                .map(|ci| ci.arity)
                                .unwrap_or(0);
                            while cargs.len() < head_len + arity {
                                cargs.push(ctx.fresh_vty());
                            }
                            Some(ValueTy::Con(
                                c.clone(),
                                ctx.env.builtin_owner(&c.as_str(&ctx.env)),
                                cargs,
                            ))
                        }
                        None => None,
                    }
                }
                _ => None,
            };
            // THE METHOD'S OWN PARAMETER TYPE IS THE ARGUMENT'S EXPECTATION.
            //
            // `first :: a b c -> a (Tuple2 b d) (Tuple2 c d)` says the argument
            // IS `a b c`, so that is what the argument must be typed AT. Typing
            // it with no expectation left `a` free, and the instance selection
            // below then had nothing to match (`match_ctor_pattern` needs the
            // concrete container's head). MEASURED (OD-166): with the pattern
            // supplied as the expectation, the same three probes that isolated
            // the missing hop still behave — `k :: Kleisli Maybe Double Double;
            // k = arr (…)` and `first (…) :: Kleisli Maybe (…) (…)` compile,
            // while a TRULY ambiguous `k = first (arr (…))` reports an ambiguous
            // type variable exactly as GHC 9.10.3 does.
            //
            // The concrete `container_expected` (derived from an enclosing
            // expectation) still wins when it exists: it carries the instance
            // head's arguments (`m := Maybe`), which the bare pattern cannot.
            let pattern = class_var_pattern(ctx, sig, container_idx);
            let container_vty = match container_expected {
                Some(ce) => infer_method_value_vty_expected(
                    ctx,
                    &args[container_idx],
                    "argument",
                    Some(ce),
                )?,
                None => infer_method_value_vty_expected(
                    ctx,
                    &args[container_idx],
                    "argument",
                    Some(pattern.clone()),
                )?,
            };
            // Typing the argument may have solved its variable through the
            // substitution (`g [1.0, 2.0]` returns `TyConApp(t, [Double])` while
            // `t` is already bound to `[]`). Matching on the RESOLVED type is
            // what lets instance selection see the constructor; the raw type
            // still carried the stale head variable.
            let container_vty = ctx.subst.resolve_value(&container_vty);
            // An OPEN container is a deferred constraint, not a failed call
            // (Haskell 2010 §4.5). `f xs = length xs` has `xs :: a` until the
            // caller supplies the list; the class variable `t` is the fresh
            // constructor standing for `a = t e`. Leaving the argument typed
            // as the nominal pattern (`Con("t", …)`) would leak that matching
            // device into the inferred scheme — the reason the earlier
            // deferral arm was reverted — so the argument's own variable is
            // kept and unified with a `TyConApp(t, e)` shape instead.
            let open_class_var: Option<TypeVarId> = match &container_vty {
                ValueTy::Var(_) => Some(ctx.fresh_id()),
                ValueTy::TyConVar(t) | ValueTy::TyConApp(t, _) => Some(*t),
                _ => None,
            };
            if let Some(cv_var) = open_class_var {
                ctx.residual.push(Residual {
                    class: class_name.clone(),
                    var: cv_var,
                    span,
                    literal: false,
                    from: None,
                });
                let mut fresh_ids: Vec<ValueTy> = Vec::new();
                for _ in 0..8 {
                    fresh_ids.push(ctx.fresh_vty());
                }
                let mut it = fresh_ids.into_iter();
                let (param_tys, ret) = signature_param_and_result_tys_conv(
                    &ctx.env,
                    ctx.module,
                    &class_var,
                    &ClassVarSubst::Var(cv_var),
                    sig,
                    || it.next().unwrap_or(ValueTy::double_ty(&ctx.env)),
                );
                if let Some(pt) = param_tys.get(container_idx) {
                    unify_value(
                        &ctx.env,
                        &container_vty,
                        pt,
                        &mut ctx.subst,
                        args[container_idx].span(),
                    )?;
                }
                let mut arg_vtys = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    if i == container_idx {
                        arg_vtys.push(ctx.subst.resolve_value(&container_vty));
                    } else {
                        let exp = param_tys
                            .get(i)
                            .cloned()
                            .unwrap_or(ValueTy::double_ty(&ctx.env));
                        arg_vtys.push(infer_method_value_vty_expected(
                            ctx,
                            a,
                            "argument",
                            Some(exp),
                        )?);
                    }
                }
                let ret_ty = ret.unwrap_or_else(|| ctx.fresh_vty());
                if let Some(exp) = expected.as_ref() {
                    unify_value(&ctx.env, &ret_ty, exp, &mut ctx.subst, span)?;
                }
                return Ok(ArrowTy::value_channel(ret_ty));
            }
            // Constraint instance: bind head args from the container's LEADING
            // args and discharge the constraints, then match the class pattern
            // against the REMAINING args.
            // A declared NEWTYPE head (`IO`, `ST s`, `STM`) is the SAME head as
            // the instance it selects; reading only `Con` left `head_args` empty
            // for all three, and every method call on them failed with "the
            // argument type does not apply `m`".
            let container_head: Option<String> = match &container_vty {
                ValueTy::Con(c, _, _) => Some(c.as_str(&ctx.env)),
                _ => None,
            };
            let (head_args, _) = match &container_head {
                Some(c) => bind_constraint_instance(ctx, &class_name, c, &container_vty, span)?,
                None => (vec![], vec![]),
            };
            // A declared NEWTYPE head is `Newtype(..)` in the value model while
            // its instance keys the same head, so both shapes must read their
            // arguments here. Without the Newtype arm `IO`/`ST s`/`STM` had an
            // EMPTY argument list and every method call on them failed with
            // "the argument type does not apply `m`".
            let concrete_args = match &container_vty {
                ValueTy::Con(_, _, a) => a.clone(),
                _ => vec![],
            };
            // The pattern was built BEFORE the argument was typed, so that it
            // could be that typing's expectation.
            // A partial instance head (`Kleisli m`, head_args = ["m"]) means the
            // pattern matches the concrete container's args AFTER the bound
            // head args (`Kleisli Maybe Double Double` → match `[Double, Double]`).
            let match_target = if head_args.is_empty() {
                container_vty.clone()
            } else {
                match &container_vty {
                    ValueTy::Con(c, owner, _) => {
                        ValueTy::Con(c.clone(), *owner, concrete_args[head_args.len()..].to_vec())
                    }
                    _ => container_vty.clone(),
                }
            };
            let ctor = match ctx.env.match_ctor_pattern(
                &class_var,
                &pattern,
                &match_target,
                &mut ctx.subst,
            ) {
                Some(c) => c,
                // A CONTAINER STILL A VARIABLE IS A DEFERRED CONSTRAINT, NOT A
                // FAILED CALL (§4.5: an unresolved class constraint is a
                // RESIDUAL, spent when the type becomes known).
                //
                // MEASURED: `f xs = length xs` reported "the argument type does
                // not apply `t`", because `xs`'s type is a variable at the call
                // — while the caller's `f [1.0]` fixes `xs := [Double]` one step
                // later. GHC accepts the same program by recording the
                // constraint, and so does rill's own result-directed path (the
                // `deferred` arm below); the class-variable-in-PARAMETER path
                // was the one place that turned "not known yet" into an error.
                //
                // The METHOD is then typed directly from its signature, which
                // is what a class method IS (an ordinary function here): the
                // class variable stays the pattern's own head, the argument
                // keeps that shape, and the residual carries the demand to a
                // stage that knows the container.
                // THE CONTAINER IS STILL THE PATTERN ITSELF (`Con(t, args)`,
                // `t` the class variable): `infer_method_value_vty_expected`
                // typed the argument AT that expectation, so an argument whose
                // type is not known yet carries the pattern rather than a real
                // constructor. That is "not decided yet", not "does not apply".
                // ONLY A HIGHER-KINDED CONTAINER IS DEFERRED.
                //
                // The class variable must be APPLIED to an argument (`t a`,
                // `Foldable`/`Monad`/`Functor`) — that is the case where the
                // head is a type CONSTRUCTOR the argument has not fixed yet.
                // A plain `Num a`/`Eq a` sits in the ARGUMENT's position, and
                // its parameter is the class variable itself: deferring that
                // would turn `n + 1.0` inside an unannotated definition into an
                // unresolved `Num ?` (MEASURED: 8 tests fell over with "cannot
                // resolve method `+` of `Num`: the argument type is not
                // concrete").
                None => {
                    return Err(CompileError::Type {
                        msg: format!(
                            "cannot resolve method `{name}` of `{class_name}`: the argument type \
                             does not apply `{class_var}`"
                        ),
                        span: args[container_idx].span(),
                    });
                }
            };
            let (_, params, body) = match ctx.env.resolve_method(name, ctor.as_str(), ctx.module) {
                Some(r) => r,
                None => match ctx.env.class_default(&class_name, name, ctx.module) {
                    Some((params, body)) => (class_name.clone(), params, body),
                    None => {
                        return Err(CompileError::Type {
                            msg: format!(
                                "no instance of `{class_name}` for constructor `{ctor}` and no default for `{name}`"
                            ),
                            span,
                        });
                    }
                },
            };
            if params.len() != args.len() {
                return Err(CompileError::Type {
                    msg: format!(
                        "method `{name}` of `{class_name}` expects {} argument(s), got {}",
                        params.len(),
                        args.len()
                    ),
                    span,
                });
            }
            // Phase 2: infer the remaining args with their signature param type
            // as expected (so `bind mx (fn x -> return x)` resolves `return` by
            // the monad), then bind all params.
            // The substitution carries the instance head's BOUND arguments:
            // `instance Monad (ST s)` means the class variable stands for
            // `ST s`, so a use `m a` must become `ST s a` — with the bare head
            // it became `ST a`, one argument short, and unification against the
            // real `ST s a` failed.
            let head_arg_tys: Vec<ValueTy> = head_args
                .iter()
                .map(|h| {
                    ctx.head_arg(h)
                        .cloned()
                        .unwrap_or_else(|| ValueTy::Var(ctx.bump()))
                })
                .collect();
            let (mut param_tys, result_ty) = signature_param_and_result_tys_conv(
                &ctx.env,
                ctx.module,
                &class_var,
                &ClassVarSubst::Ctor(ctor.clone(), head_arg_tys),
                sig,
                || ValueTy::Var(ctx.bump()),
            );
            // A partial instance head (`Kleisli m` → head arg `m`): the
            // signature-converted container type drops the head (`a b c` →
            // `Data("Kleisli", [b, c])`). Prepend the head args bound at the
            // call site (`m := Maybe`) so the arg expected types carry the full
            // concrete container (`Data("Kleisli", [Maybe, b, c])`) — a
            // result-directed second arg (`arr g`) then resolves `return` by the
            // monad.
            prepend_instance_head_args(
                &ctx.env,
                ctx.module,
                &class_name,
                &mut param_tys,
                &ctor,
                &ctx.type_var_bindings,
                || ValueTy::Var(ctx.bump()),
            );
            // The body's expected type is the method's own RESULT (with the
            // instance head args restored), so a default/instance body that
            // calls other class methods threads its concrete container into
            // them (`both f g = compose (first f) (second g)` → `compose` sees
            // `Kleisli m …`). Without this the body is inferred with no expected
            // and the nested `arr`/`first`/`second` calls fail with "expected
            // type unknown". The result shares fresh vars with `param_tys`.
            let body_expected = result_ty.map(|mut rt| {
                prepend_instance_head_args(
                    &ctx.env,
                    ctx.module,
                    &class_name,
                    std::slice::from_mut(&mut rt),
                    &ctor,
                    &ctx.type_var_bindings,
                    || ValueTy::Var(ctx.bump()),
                );
                rt
            });
            let mut arg_vtys = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                if i == container_idx {
                    // The container argument IS the method's container
                    // parameter: unify the two so the payload/head args inside
                    // it are shared with the remaining parameters. Without this
                    // the type variable a caller binds from the container (the
                    // element type in `x <- mx`) never meets the method's own
                    // `a`, so a `do`-bound name keeps an unconstrained type
                    // until its first use — enough to let a cell from one ST
                    // region be used inside another.
                    if let Some(exp) = param_tys.get(i) {
                        unify_value(&ctx.env, &container_vty, exp, &mut ctx.subst, a.span())?;
                    }
                    arg_vtys.push(container_vty.clone());
                } else {
                    let exp = param_tys
                        .get(i)
                        .cloned()
                        .unwrap_or(ValueTy::double_ty(&ctx.env));
                    arg_vtys.push(infer_method_value_vty_expected(
                        ctx,
                        a,
                        "argument",
                        Some(exp),
                    )?);
                }
            }
            // Mirror of the lowering guard (lower.rs, constructor-class branch):
            // the key arms ONLY around the inlined BODY, not the arguments.
            // Arguments may legally inline other methods' defaults that
            // reference this method (the method-lifting composition — `both`'s
            // default reaches `compose` again through `second`'s default body
            // while the outer `compose`'s second argument is inferred); genuine
            // recursion (a body calling its own method name) is still caught.
            // Mirror of the lowering guard (lower.rs, constructor-class branch):
            // the key arms ONLY around the inlined BODY, not the arguments.
            // Arguments may legally inline other methods' defaults that
            // reference this method (the method-lifting composition — `both`'s
            // default reaches `compose` again through `second`'s default body
            // while the outer `compose`'s second argument is inferred); genuine
            // recursion (a body calling its own method name) is still caught.
            // The inline is the SAME act as every other dispatch site — see
            // `inline_instance_body`, which now owns the guard the old comment
            // here described. What stays branch-specific is the container/param
            // unification ABOVE: an arity>=1 class has a container that binds
            // the payload variable (`a` in `m a`).
            let body_vty = inline_instance_body(
                ctx,
                InlineCall {
                    class_name: &class_name,
                    ty_name: &ctor,
                    container: Some(&container_vty),
                    method: name,
                    class_var: &class_var,
                    cv_subst: ClassVarSubst::Ctor(ctor.clone(), Vec::new()),
                    sig,
                    body: &body,
                    params: &params,
                    arg_vtys: &arg_vtys,
                    param_bindings: ParamBindings::Arguments,
                    body_expected,
                    span,
                },
            )?;
            return Ok(ArrowTy::value_channel(body_vty));
        }
    }
    // A LANGUAGE PRIMITIVE: an ordinary curried application of its DECLARED
    // signature. No table decides the type — the declaration does — so a call
    // is checked by the same rule every user definition uses.
    if let Some(sig) = ctx.env.builtin_sig(name, ctx.module).cloned() {
        // INSTANTIATE so the implicit variables share ONE mapping across the
        // whole application: `cons : a -> [a] -> [a]` must use the same `a` in
        // both parameters and the result.
        let mut vars: HashMap<String, ValueTy> = HashMap::new();
        if let Ok(vty) = instantiate_builtin_sig_vty(ctx, &sig, &mut vars) {
            let (params, ret) = crate::types::ty::flatten_thunk(&vty);
            let what = format!("builtin `{name}`");
            return apply_args_curried(
                ctx,
                &params.iter().map(|t| (*t).clone()).collect::<Vec<_>>(),
                &ret.clone(),
                args,
                span,
                &what,
            );
        }
    }
    // Foreign (FFI) declaration: validate arity + scalar params from the
    // language signature, then type as a signal arrow. Signal and scalar params
    // occupy positional arg slots in declaration order (`gain _ 0.5` → the
    // buffer at args[0], the constant at args[1]). The arity is the DECLARED
    // count: a signature has no variadic tail.
    if let Some((fowner, fsig)) = ctx
        .env
        .value_decl(name, ctx.module)
        .and_then(|(o, d)| match d {
            crate::ast::Decl::Foreign { sig, .. } => Some((o, sig.clone())),
            _ => None,
        })
    {
        if let Some(sig) = crate::types::ffi::ffi_sig_from_typeexpr(&ctx.env, name, &fsig, fowner) {
            // A foreign signature is an ordinary arrow: applying FEWER
            // arguments than it declares is PARTIAL APPLICATION (Haskell 2010
            // §4.3.3), and the result is the remaining arrow. There is no
            // "omittable trailing buffer" case — a buffer argument is an
            // ordinary argument, exactly as `build_ffi_arrow` says ("an operand
            // is an ordinary value … there is no buffer count to honour").
            //
            // A SURPLUS argument applies to the RESULT (§4.3.3's `f a b` =
            // `(f a) b`), and the result is a buffer, not a function — so a
            // surplus is the arity error the shared rule reports, with the
            // signature's declared count.
            // The arguments are now exactly the declared ones (a shorter call
            // was the partial application above, a longer one the arity error),
            // so the call is an ordinary curried application: ONE rule, shared
            // with the builtin path.
            let what = format!("foreign `{name}`");
            return apply_args_curried(ctx, &sig.params, &sig.ret, args, span, &what);
        }
    }
    // A first-class function value bound to a LOCAL (a lambda parameter, a
    // let/match binding): `f x` where `f` is a `Func`. Locals SHADOW top-level
    // decls of the same name (lexical scoping), so this runs before the decl
    // path. The local's value type is unified with a fresh `Func` signature of
    // the applied arity — this both type-checks the arguments AND binds an
    // as-yet unresolved lambda parameter to a `Func` (value variables record
    // through `subst.value_map`). A local already resolved to a concrete
    // `Func` (a HOF parameter applied twice) applies against that signature, so
    // an arity inconsistency is rejected.
    if let Some(local) = ctx.locals.get(name).cloned() {
        if local.arity_out() == 1 {
            let lty = &local.vty;
            let resolved = ctx.subst.resolve_value(lty);
            // A `Forall`-typed local (`g :: forall a. a -> a` from a rank-2
            // parameter) is instantiated at THIS use before its arrow spine is
            // read.
            let resolved = match resolved {
                ValueTy::Forall(p) => instantiate_forall(ctx, &p, span),
                other => other,
            };
            // A resolved function value is a curried NEST of single-argument
            // thunks (`\a -> \b -> …`), so its total arity comes from
            // flattening the chain. An unresolved parameter (a `Var`) is bound
            // to a fresh nest of the applied arity — nested, not flat, so it
            // unifies with the lambda actually passed for it.
            let (arg_tys, ret_tys, unresolved) = match &resolved {
                ValueTy::Thunk(..) => {
                    let (flat, r) = crate::types::ty::flatten_thunk(&resolved);
                    let owned: Vec<ValueTy> = flat.iter().map(|a| (*a).clone()).collect();
                    (owned, r.clone(), false)
                }
                _ => {
                    let ret = ctx.fresh_vty();
                    (
                        (0..args.len()).map(|_| ctx.fresh_vty()).collect::<Vec<_>>(),
                        ret,
                        true,
                    )
                }
            };
            if unresolved {
                // An UNRESOLVED parameter has no signature to count, so the
                // call defines the arity: bind the local to a fresh nest of the
                // applied arity and unify the arguments against it.
                let func_ty = nest_thunk(&arg_tys, ret_tys.clone());
                unify_value(&ctx.env, lty, &func_ty, &mut ctx.subst, span)?;
                for (a, pty) in args.iter().zip(arg_tys.iter()) {
                    let vt = infer_method_value_vty(ctx, a, "argument")?;
                    unify_value(&ctx.env, &vt, pty, &mut ctx.subst, a.span())?;
                }
                return Ok(ArrowTy::value_channel(ret_tys.clone()));
            }
            // A RESOLVED function value has a real curried type: `arg_tys` are
            // its parameters and `ret_tys` its result, so the shared rule
            // decides the call (`f 1.0` of a two-parameter local is the curried
            // remainder).
            let ret = ret_tys.clone();
            let what = format!("`{name}`");
            return apply_args_curried(ctx, &arg_tys, &ret, args, span, &what);
        }
    }
    // Class-constrained definition (`mk :: Ix i => Tuple2 i i -> …`): the scheme
    // came from the definition's signature, so its class variable is solved from
    // the call's arguments and its context discharged against them. A DUAL name
    // (a method that is also a constrained definition — `index` is both `Ix`'s
    // offset method and the array accessor) must first be routed: when the
    // body's GIVEN constraint witnesses the METHOD's class-var pattern, the call
    // is the method, not the definition.
    if !ctx.locals.contains_key(name) {
        if let Some(sig) = ctx.env.constrained_sig(name, ctx.module).cloned() {
            let routes_to_method = args.first().is_some_and(|first| {
                ctx.env.class_of_method(name, ctx.module).is_some()
                    && probe_first_arg_solves_class_var(ctx, name, first)
            });
            if !routes_to_method {
                return infer_constrained_apply(ctx, name, &sig, args, span, expected);
            }
        }
    }
    // User-defined function: λ-params are consumed, signal ports remain open
    if let Some(scheme) = ctx.decls.get(name).cloned() {
        // Func-value application: `f = double` binds `f` to `ValueTy::Thunk`,
        // and `f x` dispatches to the referenced definition by instantiating
        // its scheme (v1 resolves calls at compile time — `reduce` β-reduces
        // the body for lowering). The referenced definition's arity must match
        // the applied arguments.
        if let ValueTy::Thunk(_, _) = &scheme.ty.vty {
            let ref_name = func_target(ctx, name);
            let target = ctx.decls.get(ref_name.as_str()).cloned();
            // A closure-valued definition (a lambda literal, or an
            // application/ref chain that produces one) dispatches at
            // RUNTIME — `add2 = adder 2.0`, `main = add2 3.0`. Its call
            // type comes from the Func signature, and the args are value
            // expressions unified against the parameter types.
            let apply_by_signature = target
                .as_ref()
                .is_some_and(|ts| ts.lam_count == 0 && matches!(&ts.ty.vty, ValueTy::Thunk(_, _)));
            if apply_by_signature {
                // Instantiate the quantified Func signature so every call
                // site gets FRESH value-type variables (rank-N value
                // polymorphism). Without instantiation, a closure-valued
                // decl with a free value var in its signature
                // (`id2 = fn x -> x` → `Func([Var(v)],[Var(v)])`) shares
                // that var across applications: the first call binds it,
                // and a second call at another type re-unifies against the
                // bound var and fails.
                //
                // The scheme's CONTEXT travels with it: an unsigned definition's
                // context is the constraint its body demanded
                // (`f x = x * 2.0` is `Fractional a => a -> a`), and a call site
                // is where it is discharged. Dropping it let `f (1 :: Int)`
                // compile and answer `2.0` where GHC 9.10.3 reports
                // `No instance for 'Fractional Int'` (OD-89).
                let (inst, scheme_constraints) = ctx.instantiate_with_constraints(&scheme);
                for (class, var) in scheme_constraints {
                    ctx.residual.push(Residual {
                        class,
                        var,
                        span,
                        literal: false,
                        from: None,
                    });
                }
                let (arg_tys, ret_tys) = match &inst.vty {
                    ValueTy::Thunk(..) => crate::types::ty::flatten_thunk(&inst.vty),
                    _ => {
                        return Err(CompileError::Type {
                            msg: format!("`{name}` must be a function value"),
                            span,
                        })
                    }
                };
                // Partial application (currying): fewer args than the
                // signature produce a function over the remaining parameters.
                // `add3 = add 3.0` types as `Func([Double], [Double])`.
                if args.len() < arg_tys.len() {
                    for (a, pty) in args.iter().zip(arg_tys.iter()) {
                        let vt = infer_method_value_vty_expected(
                            ctx,
                            a,
                            "argument",
                            Some((*pty).clone()),
                        )?;
                        unify_value(&ctx.env, &vt, pty, &mut ctx.subst, a.span())?;
                    }
                    let remaining: Vec<ValueTy> =
                        arg_tys[args.len()..].iter().map(|a| (*a).clone()).collect();
                    return Ok(ArrowTy::value_channel(nest_thunk(
                        &remaining,
                        ret_tys.clone(),
                    )));
                }
                if args.len() > arg_tys.len() {
                    let what = format!("`{name}`");
                    check_application_arity(arg_tys.len(), args.len(), span, &what)?;
                }
                // Pin the application's RESULT type to the caller's expected
                // type BEFORE the arguments infer: a chain whose container is
                // fixed only by its result (`apply (compose (arr f) (arr g))
                // 3.0` matched by `Just v` → `m := Maybe`) then binds the
                // monad ahead of the inlined instance bodies, so their
                // `return`/`bind` resolve by instance.
                pin_result_to_expected(ctx, &ret_tys, expected.as_ref(), span)?;
                for (a, pty) in args.iter().zip(arg_tys.iter()) {
                    // A generalised parameter (`g = \y -> f y`, `g y = f y`
                    // schemes as `a -> a`) is a FRESH variable of this
                    // instantiation. An integer literal must DEFER against it:
                    // the literal's type IS its expected type (Haskell 2010
                    // §6.4.1 `fromInteger`), so binding the fresh variable to
                    // the `Int` a context-free literal defaults to decides the
                    // literal before the enclosing expectation is known, and
                    // `show_double (g 9223372036854775808)` then fails to
                    // unify instead of taking `Double`. Deferring leaves the
                    // variable free for the call's own result to receive the
                    // expectation from.
                    let bare_var = matches!(ctx.subst.resolve_value(pty), ValueTy::Var(_));
                    if bare_var && a.is_int_literal() {
                        continue;
                    }
                    let vt =
                        infer_method_value_vty_expected(ctx, a, "argument", Some((*pty).clone()))?;
                    // PARK M10: a signature-less CURRIED definition
                    // (`at a i = a ! i`) is typed as a VALUE (its λ-chain), so
                    // the structured parameter shapes its body recovered
                    // (`Array i e` from the constrained `index`) land straight
                    // in the scheme — shapes the user never wrote. A call-site
                    // mismatch thus dumps the recovered `App` shapes as if
                    // they were the user's own source. Point at the missing
                    // signature instead of dumping those shapes.
                    if let Err(e) = unify_value(&ctx.env, &vt, pty, &mut ctx.subst, a.span()) {
                        if ctx.retry_inferred_decls.contains(name) {
                            return Err(CompileError::Type {
                                msg: format!(
                                    "argument mismatch in a call to `{name}`: {e}. \
                                     `{name}` has no signature, so its parameter \
                                     types are inferred from its body and are \
                                     invisible here — annotate the parameter's type \
                                     to check the call against an explicit signature"
                                ),
                                span: a.span(),
                            });
                        }
                        return Err(e);
                    }
                }
                return Ok(ArrowTy::value_channel(ret_tys.clone()));
            }
            if let Some(ref_scheme) = target {
                // The referenced definition's type IS a curried function type
                // (`ref_scheme` is a `Thunk`), so a call with fewer arguments is
                // a PARTIAL application and yields the curried remainder
                // (Haskell 2010 §4.3.3 — `f 1.0` of a two-λ target is
                // GHC-valid). The arity judgement is the shared one; the
                // argument CHECKING stays here, because a signature-less
                // definition's formal types are recovered from its body and get
                // this site's own diagnostic (PARK M10).
                // ARITY COMES FROM THE TYPE, not from `lam_count`.
                // `lam_count` counts the λs of the definition's HEAD, and a
                // signature whose RESULT is an arrow makes the two disagree:
                // measured on GHC 9.10.3,
                //
                //     f :: Double -> (Double -> Double)
                //     f x = \y -> x + y
                //     f 1.0 2.0        -- ACCEPTED
                //
                // has `lam_count == 1` and a call arity of 2. The type is the
                // authority (Haskell 2010 §4.3.3: application consumes one
                // parameter of a function type), so the verdict is taken from
                // the scheme's own arrow spine, flattened.
                let arity = match &ref_scheme.ty.vty {
                    ValueTy::Thunk(..) => {
                        crate::types::ty::flatten_thunk(&ref_scheme.ty.vty).0.len()
                    }
                    _ => crate::types::ty::arrow_arity(&ref_scheme.ty.vty),
                };
                // The scheme's CONTEXT travels with the instantiation: an
                // unsigned definition's context is what its body demanded
                // (`f x = x * 2.0` is `Fractional a => a -> a`), and this call
                // site is where it is discharged. Dropping it let `f (1 :: Int)`
                // compile and answer `2.0` where GHC 9.10.3 reports `No
                // instance for 'Fractional Int'` (OD-89).
                let (ty, ref_constraints) = ctx.instantiate_with_constraints(&ref_scheme);
                for (class, var) in ref_constraints {
                    ctx.residual.push(Residual {
                        class,
                        var,
                        span,
                        literal: false,
                        from: None,
                    });
                }
                // A named definition applied to its full argument list: the
                // arguments still must match the formal parameter types
                // (Haskell 2010 §4.1.3). `ty` is this call's instantiation, so a
                // polymorphic definition (a generalized `a -> a`) defers instead
                // of being pinned by this call.
                check_def_call_args(ctx, name, args, &ty.vty)?;
                // A SURPLUS argument is an ordinary application step, not an
                // arity verdict: it meets the RESULT type. Measured on GHC
                // 9.10.3, `f x = x; f 1.0 2.0` is "No instance for Fractional
                // (t0 -> Double)" — the SAME shape the λ-callee path produces,
                // because arity > 1 is sugar for a curried nest and an extra
                // argument can only be a wrong TYPE.
                let what = format!("`{name}` references `{ref_name}`, which");
                let applied = match applied_result(ctx, &ty.vty, args.len()) {
                    Some(t) => t,
                    None => {
                        // A SURPLUS argument meets the RESULT, which is not a
                        // function: GHC reports a type mismatch, never an arity
                        // verdict (measured: "No instance for Fractional (t0 ->
                        // Double)").
                        let got = args.len();
                        check_application_arity(arity, got, span, &what)?;
                        return Err(CompileError::Type {
                            msg: format!(
                                "{what} is applied to more arguments than its type takes: \
                                 the surplus argument meets a non-function result"
                            ),
                            span,
                        });
                    }
                };
                return Ok(ArrowTy::value(applied));
            }
        }
        let scheme_arity = crate::types::ty::arrow_arity(&scheme.ty.vty);
        // A CALL DEFINES THE ARITY OF AN UNRESOLVED BINDING (OD-113).
        //
        // `let f = g in f x` binds `f` to a bare name, so its placeholder
        // scheme has no arrows and `arrow_arity` is 0 — but `g` is a PARAMETER
        // whose type is still a variable, so nothing has told `f` that it is a
        // function. `f x` is exactly what tells it, and GHC 9.10.3 accepts it.
        //
        // A resolved variable goes through `applied_result`/`check_application_arity`
        // below; this arm handles the unresolved case the same way the LOCALS
        // path already does for a λ-parameter (`f x` where the parameter is
        // still a `Var`): bind the type to a fresh curried nest of the applied
        // arity and unify the arguments against it.
        //
        // Restricted to `Var`/`TyConVar` on purpose: a CONCRETE type really does
        // fix the arity, so `x :: Double; x 1.0` must stay the arity error.
        if matches!(
            ctx.subst.resolve_value(&scheme.ty.vty),
            ValueTy::Var(_) | ValueTy::TyConVar(_)
        ) && !args.is_empty()
        {
            let mut arg_tys: Vec<ValueTy> = Vec::with_capacity(args.len());
            let ret = ctx.fresh_vty();
            for a in args {
                let vt = infer_method_value_vty(ctx, a, "argument")?;
                arg_tys.push(vt);
            }
            let wanted = nest_thunk(&arg_tys, ret.clone());
            unify_value(&ctx.env, &scheme.ty.vty, &wanted, &mut ctx.subst, span)?;
            return Ok(ArrowTy::value_channel(ret));
        }
        if args.len() != scheme_arity {
            // Partial application of a named definition (`add5 = add2 5.0` where
            // `add2` takes two λ-params): the remaining λ-params become the
            // value arguments of a first-class function value. The applied args
            // must be value scalars, unified against Double (v1 λ-params are
            // Double-typed).
            if args.len() < scheme_arity {
                let remaining = scheme_arity - args.len();
                for a in args {
                    let vt = infer_const_value(ctx, a)?;
                    unify_value(
                        &ctx.env,
                        &vt,
                        &ValueTy::double_ty(&ctx.env),
                        &mut ctx.subst,
                        a.span(),
                    )?;
                }
                return Ok(ArrowTy::value_channel(nest_thunk(
                    &vec![ValueTy::double_ty(&ctx.env); remaining],
                    ValueTy::double_ty(&ctx.env),
                )));
            }
            // A surplus argument here is still an application step against a
            // non-function result, so the reason is the mismatch, not a count
            // (GHC: "No instance for Num (t0 -> Double)").
            return Err(CompileError::Type {
                msg: format!(
                    "`{name}` expects {} argument(s), got {}: the surplus argument \
                     meets the result type, which is not a function",
                    scheme_arity,
                    args.len()
                ),
                span,
            });
        }
        // The scheme's CONTEXT travels with the instantiation: an unsigned
        // definition's context is what its body demanded (`f x = x * 2.0` is
        // `Fractional a => a -> a`), and this call site is where it is
        // discharged. Dropping it let `f (1 :: Int)` compile and answer `2.0`
        // where GHC 9.10.3 reports `No instance for 'Fractional Int'` (OD-89).
        let (ty, scheme_constraints) = ctx.instantiate_with_constraints(&scheme);
        for (class, var) in scheme_constraints {
            ctx.residual.push(Residual {
                class,
                var,
                span,
                literal: false,
                from: None,
            });
        }
        // Check every actual argument against the definition's formal parameter
        // type (Haskell 2010 §4.1.3: application requires the argument type to
        // match the parameter type). The formal types are the scheme's leading
        // `Thunk` captures — the same derivation
        // `Lowerer::fn_param_tys` reads, so the two cannot disagree.
        check_def_call_args(ctx, name, args, &ty.vty)?;
        let rr = applied_result(ctx, &ty.vty, scheme_arity).unwrap_or_else(|| ty.vty.clone());
        return Ok(ArrowTy::value(rr));
    }
    // Fallback: a reference that is NEITHER a class method NOR a known
    // declaration — a builtin (`abs`, `sin`, `+`) or a name this arm must type
    // from its own reference type.
    //
    // ONE ARGUMENT PER STEP (Haskell 2010 §4.3.3). The parser has already
    // curried `f a b` into `Apply(Apply(Ref f, a), b)`, and this arm is reached
    // with the WHOLE flattened spine, so it must walk that spine one argument at
    // a time: apply `args[0]`, then apply the RESULT to `args[1]`, and so on.
    //
    // It used to take `args[0]` and drop the rest. That is not a partial
    // application — it silently DISCARDED arguments the source wrote, so
    // `foldlOverList f z xs` came back as the two-parameter remainder
    // `b -> [a] -> b` (MEASURED) while the same shape against a declaration in
    // the program's own module answered its result type. The unary rule is not
    // a stylistic preference here: the surplus arguments are applications of a
    // RESULT, and which result they meet is decided by the step just before.
    // THE TEXT'S SCOPE, not the caller's (§5.5.2): an inlined body from
    // another module names ITS definitions, so the fallback ref resolves from
    // `owner` — the same qualifier every other arm uses.
    let callee = infer_ref_owned(ctx, name, owner, span, None)?;
    if args.is_empty() {
        return Ok(callee);
    }
    let mut cur = callee;
    for (step, arg) in args.iter().enumerate() {
        // A `Forall`-typed callee is INSTANTIATED at this use before its arrow
        // spine is read (`g : forall a. a -> a`, a field projection, or a
        // curried result `Int -> forall a. a -> a`).
        let resolved_cur = ctx.subst.resolve_value(&cur.vty);
        let step_cur = match resolved_cur {
            ValueTy::Forall(p) => ArrowTy::value(instantiate_forall(ctx, &p, arg.span())),
            other => ArrowTy::value(other),
        };
        let expected_param = match ctx.subst.resolve_value(&step_cur.vty) {
            ValueTy::Thunk(param, _) => Some(param.as_ref().clone()),
            _ => None,
        };
        let at = infer_method_value_vty_expected(ctx, arg, "argument", expected_param.clone())?;
        let at = ArrowTy::value(at);
        let what = if step == 0 {
            name.to_string()
        } else {
            format!("`{name}` applied to {} argument(s)", step)
        };
        cur = apply_one(ctx, &step_cur, &at, &what, arg.span())?;
    }
    Ok(cur)
}

/// Check a named definition's actual arguments against its formal parameter
/// types.
///
/// Haskell 2010 §4.1.3 requires an application's argument type to match the
/// parameter type, so a `String` passed to a `Double` parameter is a type error —
/// builtin calls already enforce this, and a user definition must not be the one
/// hole. `fn_ty` is the call-site INSTANTIATION of the definition's scheme (fresh
/// variables per call, so polymorphic definitions stay polymorphic), and its
/// leading `Thunk` captures are exactly the formal parameters that
/// `Lowerer::fn_param_tys` derives from the definition's scheme.
///
/// A formal that resolves to a type VARIABLE is a generalized parameter
/// (`id x = x`): it accepts any argument, and unifying it here would pin the
/// definition to the first call site's type. Such a formal DEFERS — argument
/// inference is skipped entirely, leaving the previous behaviour intact.
///
/// ONE widening survives: a buffer is an ordinary value, so a numeric formal
/// takes a `Buffer` argument and a `Buffer` formal takes any value.
///
/// Everything else goes through [`unify_value`], whose failure is reported as an
/// error naming the definition and the argument position. In particular a
/// `Double` formal does NOT accept an `Int` argument: Haskell 2010's `Num` gives
/// `Int` and `Double` separate instances, so `f :: Double -> Double` applied to
/// a bound `Int` is a type error in GHC, and it is one here. The `Int`-into-
/// `Double` allowance that used to sit here existed only because a
/// signature-less body's numeric operations defaulted to a concrete `Double`
/// instead of generalising to `Num a => …`; measured on the current tree,
/// removing it changes NO test, and `sum2 p = p.first + p.second` still works at
/// `Int`, `Double` and `Integer`.
fn check_def_call_args(
    ctx: &mut Ctx,
    name: &str,
    args: &[Expr],
    fn_ty: &ValueTy,
) -> Result<(), CompileError> {
    let formals = match fn_ty {
        ValueTy::Thunk(..) => crate::types::ty::flatten_thunk(fn_ty).0,
        _ => return Ok(()),
    };
    for (i, (a, formal)) in args.iter().zip(formals.iter()).enumerate() {
        let formal = ctx.subst.resolve_value(formal);
        if matches!(formal, ValueTy::TyConVar(_)) {
            // A type-CONSTRUCTOR variable parameter (`m`, `f`) has no value
            // shape to check against: defer.
            continue;
        }
        if matches!(formal, ValueTy::Var(_)) {
            // A generalised parameter (`id x = x` schemes as `a -> a`). The
            // variable is FRESH for this instantiation, so unifying it records
            // the call's argument type and nothing about the definition. That
            // link is what makes the RESULT type mean the argument type: with
            // the unification skipped, `g y = f y` schemed as `a -> b`, so a
            // call site could not relate its expected type to the parameter.
            //
            // An integer literal DEFERS: its type IS its expected type
            // (Haskell 2010 §6.4.1, `fromInteger`), so pinning the fresh
            // variable to the `Int` a context-free literal defaults to would
            // decide the literal before the enclosing expectation is known
            // (`show_double (f 9223372036854775808)` must type the literal at
            // `Double`).
            //
            // The link is made ONLY from an argument whose type is still an
            // unresolved variable — the `g y = f y` shape, where `y` is a bare
            // parameter reference with no type of its own. Any other argument
            // comes with a type already settled by its OWN inference: a
            // computed `2 + 3` or `if True then 1 else 2` defaults its
            // unconstrained `Num` operand to `Int`, and an annotated `d ::
            // Double` is `Double`. Committing that settled type to the fresh
            // formal would decide the argument before the enclosing
            // expectation (`show_double`) could reach it, turning the valid
            // `show_double (f (2 + 3))` into a type error.
            //
            // A numeric LITERAL is included: its own type IS a fresh variable
            // (Haskell 2010 §6.4.1 `fromInteger`), so unifying it with the
            // formal is exactly the Report's rule — and it is what keeps
            // `f x y = x <= y` applied at `Integer` from leaving the class
            // variable abstract. (The old exclusion existed only because a
            // literal used to be pinned to `Int` here, which would have decided
            // it before the enclosing expectation could.)
            {
                let actual = infer_method_value_vty(ctx, a, "argument")?;
                let resolved_actual = ctx.subst.resolve_value(&actual);
                // An UNBOXED argument does meet the formal HERE, against the
                // deferral above: its type is not a fresh variable to be
                // decided later, it is the fixed `Int#`/`Double#` the `#`
                // spelling names. Measured on GHC 9.10.3, `c (42# :: Int#)`
                // with `c :: a -> a` is "Couldn't match a lifted type with an
                // unlifted type", so the unification is what must run.
                //
                // A CONCRETE argument also meets the formal. Skipping it left the
                // parameter's class constraints unlinked from the call: `f x = x
                // * 2.0` schemes as `Fractional a => a -> a`, but `f (1 :: Int)`
                // never unified `a` with `Int`, so the `Fractional Int` the body
                // demands was never discharged and rill answered `2.0` where GHC
                // 9.10.3 reports `No instance for 'Fractional Int'` (OD-89).
                // The deferral above is about a variable that a LATER expectation
                // should decide; a concrete type is not such a variable.
                unify_value(&ctx.env, &actual, &formal, &mut ctx.subst, a.span())?;
                let _ = &resolved_actual;
            }
            continue;
        }
        let actual = infer_argument_ty(ctx, a, &formal)?;
        // A BARE named function reference (`twice d 3.0`) types as the empty
        // `Thunk([], [])` until it is applied: its arity and signature resolve
        // only at ITS call site. There is no type to compare, so the argument
        // defers — rejecting it would refuse every higher-order call that passes
        // a named function, which is valid Haskell 2010.
        if let Err(e) = unify_value(&ctx.env, &actual, &formal, &mut ctx.subst, a.span()) {
            // PARK M10 — now a contract of Task 10a, not a stopgap.
            //
            // A signature-less definition's parameter types are the shapes its
            // BODY recovered (`at = \a -> \i -> a ! i` gives `a : Array i e`
            // from the constrained `(!)`), so they are invisible at the call
            // site: the caller sees `Array a b` where it wrote nothing. GHC
            // 9.10.3 reports the same program as a plain unification mismatch
            // (`Couldn't match expected type: Array i0 a0 with actual type:
            // (a1, b0)`) and offers no fix, but rill knows WHY the parameter
            // has that shape — it is inferred, not declared — so the actionable
            // advice is to annotate. Naming the definition and pointing at the
            // annotation is what makes the recovered shape legible instead of
            // dumping it as if the user had written it.
            if ctx.retry_inferred_decls.contains(name) {
                return Err(CompileError::Type {
                    msg: format!(
                        "argument {} of `{name}` does not match: {e}. \
                         `{name}` has no signature, so its parameter types are \
                         inferred from its body and are invisible here — \
                         annotate the parameter's type to check the call against \
                         an explicit signature",
                        i + 1
                    ),
                    span: a.span(),
                });
            }
            return Err(CompileError::Type {
                msg: format!(
                    "argument {} of `{name}` has type {}, but the parameter has type {}: {e}",
                    i + 1,
                    ctx.env.type_spelling(&actual),
                    ctx.env.type_spelling(&formal)
                ),
                span: a.span(),
            });
        }
    }
    Ok(())
}

/// Whether `t` is the empty `Thunk([], [])` that a BARE named definition
/// reference carries: its arity and parameter types are resolved when it is
/// applied, so it has no signature to check against a formal parameter.
/// Infer an argument's value type for the user-definition argument check.
///
/// The formal type is threaded as the argument's EXPECTED type when the
/// argument cannot type itself — a result-directed method (`return x`, `pure
/// x`, `mempty`) needs a container — and when the formal is a FUNCTION type,
/// where the parameter and result types are what the check compares. Threading
/// it unconditionally would retype an integer literal in a `Double` parameter
/// position (`sum2 (Tuple2 { first: 1, … })`) and reject a program that the
/// `Num`-polymorphic reading accepts, so plain inference comes first.
fn infer_argument_ty(ctx: &mut Ctx, e: &Expr, formal: &ValueTy) -> Result<ValueTy, CompileError> {
    // A `Thunk` or `Forall` formal is checked WITH the formal as expectation:
    // for a `Forall` that is the skolemizing hook, whose failure IS the real
    // diagnostic (falling back to bare inference would swallow it and report a
    // pointless mismatch between the bare type and the polytype).
    if matches!(formal, ValueTy::Thunk(..) | ValueTy::Forall(_)) {
        return infer_method_value_vty_expected(ctx, e, "argument", Some(formal.clone()));
    }
    // A RESULT-DIRECTED method in argument position (`arr f`, `pure x`,
    // `return x`) can only be typed WITH an expected type: its container comes
    // from there and from nowhere else. Probing it bare first is guaranteed to
    // fail, and reporting that probe's error was the reason a working call was
    // rejected — `ap (arr f) 3.0` measured
    //
    //     name=arr nargs=1 expected=None                    ← probe, always fails
    //     name=arr nargs=1 expected=Some(Kleisli m a b)     ← the real typing
    //
    // and the probe's failure won. The expected-type attempt comes FIRST here;
    // the bare one is the fallback, for an argument that types fine on its own.
    match infer_method_value_vty_expected(ctx, e, "argument", Some(formal.clone())) {
        Ok(t) => Ok(t),
        Err(expected_err) => match infer_method_value_vty(ctx, e, "argument") {
            Ok(t) => Ok(t),
            // Report the ORIGINAL failure: it is the one that names the real
            // problem in the argument, not a follow-on expected-type mismatch.
            Err(_) => Err(expected_err),
        },
    }
}

/// Apply a single argument to a callee value type (unary application): `f : Thunk([a], [b])`,
/// `x : a` ⇒ `f x : b`. An unresolved callee `Var` is bound to a fresh unary
/// `Thunk([p], [r])`.
fn apply_one(
    ctx: &mut Ctx,
    callee: &ArrowTy,
    arg: &ArrowTy,
    name: &str,
    span: Span,
) -> Result<ArrowTy, CompileError> {
    // A `Forall`-typed callee is instantiated at the use before its arrow is
    // read (`(\x -> x) :: forall a. a -> a` applied to an argument).
    let resolved_callee = ctx.subst.resolve_value(&callee.vty);
    let callee_vty = match resolved_callee {
        ValueTy::Forall(p) => instantiate_forall(ctx, &p, span),
        other => other,
    };
    // An ACTUAL `Forall` passed to a monomorphic parameter is instantiated at
    // the use.
    let resolved_arg = ctx.subst.resolve_value(&arg.vty);
    let arg_vty = match resolved_arg {
        ValueTy::Forall(p) => instantiate_forall(ctx, &p, span),
        other => other,
    };
    match callee_vty {
        ValueTy::Thunk(param, ret) => {
            if matches!(ctx.subst.resolve_value(&param), ValueTy::Forall(_)) {
                check_type_against(ctx, &arg_vty, &param, span)?;
            } else {
                unify_value(&ctx.env, &arg_vty, param.as_ref(), &mut ctx.subst, span)?;
            }
            Ok(ArrowTy::value(ret.as_ref().clone()))
        }
        ValueTy::Var(_) => {
            let p = ctx.fresh_vty();
            let r = ctx.fresh_vty();
            unify_value(
                &ctx.env,
                &callee_vty,
                &ValueTy::thunk(p.clone(), r.clone()),
                &mut ctx.subst,
                span,
            )?;
            check_type_against(ctx, &arg_vty, &p, span)?;
            Ok(ArrowTy::value(r))
        }
        _ => Err(CompileError::Type {
            msg: format!("`{name}` is not a function value"),
            span,
        }),
    }
}

fn infer_param(
    env: &crate::types::ty::TypeEnv,
    args: &[Expr],
    span: Span,
) -> Result<ArrowTy, CompileError> {
    if args.is_empty() || args.len() > 4 {
        return Err(CompileError::Type {
            msg: "param expects 1–4 arguments: param(name, default[, min, max])".into(),
            span,
        });
    }
    // A string literal is desugared to a `[Char]` cons chain; accept that
    // shape (a literal chain of `Ch` elements ending in `[]`).
    fn is_string_literal_expr(e: &Expr) -> bool {
        match e {
            Expr::Ref(n, _, _) if n.as_str() == crate::types::ty::LIST_TY => true,
            Expr::Apply { callee, arg, .. } => {
                if let Expr::Apply {
                    callee: head,
                    arg: elem,
                    ..
                } = callee.as_ref()
                {
                    matches!(head.as_ref(), Expr::Ref(n, _, _) if n.as_str() == ":")
                        && matches!(elem.as_ref(), Expr::Ch(_, _))
                        && is_string_literal_expr(arg)
                } else {
                    false
                }
            }
            _ => false,
        }
    }
    if !is_string_literal_expr(&args[0]) {
        return Err(CompileError::Type {
            msg: "param first argument must be a string literal".into(),
            span: args[0].span(),
        });
    }
    Ok(ArrowTy::uniform(0, 1, ValueTy::double_ty(env)))
}

/// Whether `id` occurs anywhere in `t`.
///
/// A test-support predicate: it answers the freshening question the inference
/// tests ask ("did the scheme's own constraint id survive instantiation?").
#[cfg(test)]
fn vty_mentions_tyvar(t: &ValueTy, id: TypeVarId) -> bool {
    match t {
        ValueTy::Var(v) | ValueTy::TyConVar(v) => *v == id,
        ValueTy::TyConApp(f, args) => *f == id || args.iter().any(|a| vty_mentions_tyvar(a, id)),
        ValueTy::Thunk(a, r) => vty_mentions_tyvar(a, id) || vty_mentions_tyvar(r, id),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::TypeExpr;
    use crate::lexer::tokenize;
    use crate::parser::parse;

    /// Parse and type `src` as a LIBRARY module.
    ///
    /// A file with no header IS `module Main` (Haskell 2010 §5.1), so a scalar
    /// `main` in one owes `IO t` and every inference test that writes
    /// `main = 1.0` would stop at the ENTRY contract instead of the behaviour it
    /// measures. The entry contract has its own tests, which go through
    /// `infer_module` with no header on purpose.
    fn ty_of(src: &str) -> Result<TypedModule, CompileError> {
        ty_of_in(src, Mode::default())
    }

    /// [`ty_of`] under an explicit mode. TOTALITY is a mode property: `Complete`
    /// takes the Report's reading (an uncovered alternative is ⊥, §3.13) while
    /// `Realtime` refuses it, so a test about exhaustiveness must SAY which it
    /// means.
    fn ty_of_in(src: &str, mode: Mode) -> Result<TypedModule, CompileError> {
        let src = format!("module Test where\n{src}");
        let mut program = parse(&tokenize(&src).unwrap(), src.as_bytes()).unwrap();
        // `Rill` is an ordinary module the source IMPORTS (§5.3); a fixture that
        // spells only its own declarations states it here.
        crate::add_import(&mut program, crate::tests::CATALOG_MODULE);
        infer_module(&program, mode)
    }

    #[test]
    fn instantiate_freshens_the_scheme_constraint_ids() {
        // A scheme's class context must travel WITH its instantiation: the
        // recorded variable has to be the FRESHENED one the instantiated type
        // carries, otherwise two uses of one polymorphic scheme would share a
        // variable id and the second call site's solution would silently
        // overwrite the first's dictionary.
        let scheme = Scheme {
            lam_count: 1,
            wrote_params: true,
            vars: vec![7],
            constraints: vec![("Ix".to_string(), 7)],
            ty: ArrowTy {
                vty: ValueTy::thunk(
                    ValueTy::Var(7),
                    ValueTy::bool_ty(&TypeEnv::with_builtins_mode(crate::mode::Mode::default())),
                ),
            },
            body: None,
        };
        let mut ctx = Ctx {
            next: std::cell::Cell::new(0),
            subst: Subst::default(),
            decls: HashMap::new(),
            imported_names: HashSet::new(),
            locals: HashMap::new(),
            env: std::rc::Rc::new(TypeEnv::with_builtins_mode(crate::mode::Mode::default())),
            module: {
                let e = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
                e.modules
                    .iter()
                    .find(|(_, m)| m.name == crate::types::ty::COMPILER_MODULE)
                    .map(|(id, _)| *id)
                    .unwrap_or(0)
            },
            method_lifting: HashSet::new(),
            instance_typing: HashSet::new(),
            type_var_bindings: vec![HashMap::new()],
            retry_inferred_decls: HashSet::new(),
            mode: Mode::Realtime,
            nested_group_depth: 0,
            given: Vec::new(),
            in_instance_body: false,
            current_def: Vec::new(),
            ctx_scopes: Vec::new(),
            in_signed_body: false,
            dict_selections: Vec::new(),
            residual: Vec::new(),
            literal_vars: HashMap::new(),
            literal_instances: HashMap::new(),
            value_tys: HashMap::new(),
            final_pass: false,
            deferred_defaults: Vec::new(),
            deferred_demands: Vec::new(),
            default_allowed: true,
            scopes: Vec::new(),
        };
        let (ty, constraints) = ctx.instantiate_with_constraints(&scheme);
        assert_eq!(constraints.len(), 1, "the context travels with the type");
        assert_eq!(constraints[0].0, "Ix");
        let fresh = constraints[0].1;
        assert_ne!(fresh, 7, "the constraint id is freshened, not the scheme's");
        assert!(
            vty_mentions_tyvar(&ty.vty, fresh),
            "the freshened constraint variable {:?} must occur in the instantiated \
             type {:?}",
            fresh,
            ty.vty
        );
        assert!(
            !vty_mentions_tyvar(&ty.vty, 7),
            "the scheme's own id must not survive instantiation: {:?}",
            ty.vty
        );
        // Two instantiations are independent.
        let (_, again) = ctx.instantiate_with_constraints(&scheme);
        assert_ne!(
            again[0].1, fresh,
            "each instantiation gets its own fresh constraint variable"
        );
    }

    #[test]
    fn only_a_bare_class_var_result_is_selected_by_expected_type() {
        // A `mempty: m`-shaped result IS the class variable, so a call site's
        // expected type is its value — the "result-directed" solve. A result
        // that merely MENTIONS the variable (`wrap: Double -> Tuple2 a a`) is an
        // APPLICATION of it: taking the expected type as the solved value would
        // dispatch on the wrong key, so that shape must not qualify.
        let expected_shape =
            |ret: TypeExpr| TypeExpr::TFunc(vec![TypeExpr::TName("Double".into())], Box::new(ret));
        let pair_of_var = TypeExpr::TApp(
            "Tuple2".into(),
            vec![TypeExpr::TName("a".into()), TypeExpr::TName("a".into())],
        );
        assert!(
            sig_result_is_bare_class_var(&TypeExpr::TName("a".into()), "a"),
            "a bare `a` signature is the class variable itself"
        );
        assert!(
            sig_result_is_bare_class_var(&expected_shape(TypeExpr::TName("a".into())), "a"),
            "a function returning the bare class variable is result-directed too"
        );
        assert!(
            !sig_result_is_bare_class_var(&expected_shape(pair_of_var), "a"),
            "`Double -> Tuple2 a a` only MENTIONS the class variable"
        );
        assert!(
            !sig_result_is_bare_class_var(
                &TypeExpr::TFunc(
                    vec![TypeExpr::TName("Double".into())],
                    Box::new(TypeExpr::TName("b".into())),
                ),
                "a"
            ),
            "a different type variable is not the class variable"
        );
        assert!(
            sig_result_is_bare_class_var(
                &TypeExpr::TConstrained(
                    vec![("Eq".into(), "a".into())],
                    Box::new(TypeExpr::TName("a".into())),
                ),
                "a"
            ),
            "a constraint wrapper is transparent"
        );
    }

    #[test]
    fn io_main_writes_io_void() {
        // The IO form (`main = do { … }`) is the program's `IO ()` action; the
        // runner applies it to the realized `World`.
        let t = ty_of("foo = do { write Nothing stdout; return () }").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::builtin_ty(&t.type_env, "IO", vec![ValueTy::unit_ty(&t.type_env)])
        );
    }

    #[test]
    fn data_strictness_flows_into_data_info() {
        // The Haskell 2010 strictness flag parsed by the data declaration must
        // reach the type environment, because ctor lowering reads `DataInfo`
        // (never the AST) when deciding where to force.
        let t = ty_of(
            "data T = C !Double; data P = P { x :: !Double, y :: Double }; foo = P { x = 1.0, y = 2.0 }",
        )
        .unwrap();
        // Both declarations are the ONE data shape; only one has named fields.
        match t.type_env.data_of("T", t.module) {
            Some(DataInfo::Data(ctors)) => {
                assert_eq!(ctors.len(), 1);
                assert_eq!(ctors[0].name, "C");
                assert_eq!(ctors[0].fields.len(), 1);
                assert_eq!(ctors[0].fields[0].ty, ValueTy::double_ty(&t.type_env));
                assert!(ctors[0].fields[0].strict);
                assert!(ctors[0].fields[0].name.is_none());
            }
            other => panic!("expected one constructor for T, got {other:?}"),
        }
        match t.type_env.data_of("P", t.module) {
            Some(DataInfo::Data(ctors)) => {
                assert_eq!(ctors.len(), 1);
                let f = &ctors[0].fields;
                assert_eq!(f.len(), 2);
                assert_eq!(f[0].name.as_deref(), Some("x"));
                assert_eq!(f[0].ty, ValueTy::double_ty(&t.type_env));
                assert!(f[0].strict);
                assert_eq!(f[1].name.as_deref(), Some("y"));
                assert!(!f[1].strict);
            }
            other => panic!("expected one constructor for P, got {other:?}"),
        }
    }

    #[test]
    fn gain_is_1_to_1() {
        // A buffer-valued signal expression over a literal generator, scaled by
        // a scalar through `bufferMul`'s second buffer operand.
        //
        // `*` is NOT available: a buffer is not a `Num` (whole-block arithmetic
        // writes in place, while `(+) :: a -> a -> a` promises a fresh value),
        // and a scalar does not coerce into a buffer — the conversion is the
        // named constructor `bufferFromDouble`.
        let t = ty_of(r"foo = bufferMul (sine 440.0 0.5 0.0) (bufferFromDouble 0.5);").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::buffer_ty(&t.type_env, ValueTy::double_ty(&t.type_env))
        );
    }

    #[test]
    fn integrator_is_1_to_1() {
        // A foreign 1→1 builtin applied to a buffer value.
        let t = ty_of("foo = integrator (sine 440.0 0.5 0.0)").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::buffer_ty(&t.type_env, ValueTy::double_ty(&t.type_env))
        );
    }

    #[test]
    fn user_def_alias_resolves() {
        let t = ty_of("main x = gain x where { gain y = y * 0.5; }").unwrap();
        assert!(matches!(
            t.decl_schemes["main"].ty.vty,
            ValueTy::Thunk(_, _)
        ));
    }

    #[test]
    fn function_application_ok() {
        let t = ty_of("main x = g x where { g y = y * 0.5; }").unwrap();
        assert!(matches!(
            t.decl_schemes["main"].ty.vty,
            ValueTy::Thunk(_, _)
        ));
    }

    #[test]
    fn where_mutual_visibility() {
        let t = ty_of("main x = a x where { a y = y * 0.5; b y = a y; }").unwrap();
        assert!(matches!(
            t.decl_schemes["main"].ty.vty,
            ValueTy::Thunk(_, _)
        ));
    }

    #[test]
    fn top_level_mutual_visibility() {
        let t = ty_of("a x = x * 0.5; main x = a x").unwrap();
        assert!(matches!(
            t.decl_schemes["main"].ty.vty,
            ValueTy::Thunk(_, _)
        ));
    }

    #[test]
    fn top_level_reverse_order() {
        let t = ty_of("main x = g x; g y = y * 0.5").unwrap();
        assert!(matches!(
            t.decl_schemes["main"].ty.vty,
            ValueTy::Thunk(_, _)
        ));
    }

    #[test]
    fn let_expression_scoping() {
        let t = ty_of("foo = let g = 0.5 in g * 0.5").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn let_not_visible_outside() {
        assert!(ty_of("main x = let g = 0.5 in g * x; other = g").is_err());
    }

    /// [`ty_of`] through the program path (mode-carrying).
    /// A second spelling of [`ty_of`], kept because tests name it for what they
    /// measure (a fixture typing a `where`-constrained body). Same module shape,
    /// same catalog dependency — so the two can never drift.
    fn ty_with(src: &str) -> Result<TypedModule, CompileError> {
        ty_of(src)
    }

    #[test]
    fn builtin_call_is_1_to_1() {
        let t = ty_with("foo = lowpass 1000.0 0.7 (sine 440.0 0.5 0.0)").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::buffer_ty(&t.type_env, ValueTy::double_ty(&t.type_env))
        );
    }

    #[test]
    fn builtin_wrong_param_count_errors() {
        // Partial application is allowed (currying), but over-application past
        // the builtin's declared arity is a compile error.
        assert!(ty_with("main x = lowpass 1000.0 0.7 x 1.0").is_err());
    }

    #[test]
    fn builtin_ref_param_ok() {
        assert!(ty_with("lp f = lowpass f 0.7 (sine 440.0 0.5 0.0); foo = lp 1000.0").is_ok());
    }

    #[test]
    fn sample_builtin_applies_in_value_position() {
        assert!(ty_with("main = onepole 200.0 (sine 440.0 0.5 0.0)").is_ok());
    }

    #[test]
    fn transitive_var_chain_resolves() {
        let t = ty_of("main x = g x where { f y = y * 0.5; g y = f 0.5; }").unwrap();
        assert!(matches!(
            t.decl_schemes["main"].ty.vty,
            ValueTy::Thunk(_, _)
        ));
    }

    #[test]
    fn scalar_param_broadcasts_to_buffer() {
        let t = ty_of("foo = bufferMul (sine 440.0 0.5 0.0) (bufferFromDouble 0.5)").unwrap();
        // A buffer-valued main is the program's single signal output.
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::buffer_ty(&t.type_env, ValueTy::double_ty(&t.type_env))
        );
    }

    #[test]
    fn annotated_scheme_parameter_types_come_from_the_signature() {
        // Direct scheme check (white-box): `Double`-based parameters in the
        // scheme would make the definition's advertised type disagree with the
        // body that was checked against the signature.
        // The scheme is read through the PUBLIC inference path, not a
        // hand-built `Ctx`. A bespoke `Ctx` starts with empty `decls`, and ever
        // since declarations became the single source of truth (`+` is the
        // `Num` method, reached through the Prelude's own declarations rather
        // than a flat name->signature table) that context cannot resolve an
        // operator at all — measured: `unknown identifier \`+\``. The question
        // this test asks is about the SCHEME, and the scheme is what
        // `infer_module` produces.
        fn scheme_args(src: &str) -> Vec<ValueTy> {
            let toks = crate::lexer::tokenize(src).unwrap();
            let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
            let tp = infer_module(&prog, prog.mode).unwrap();
            let name = prog
                .decls
                .iter()
                .map(|d| d.name().to_string())
                .find(|n| n != "main")
                .expect("the source declares a definition besides `main`");
            match &tp.decl_schemes[&name].ty.vty {
                ValueTy::Thunk(arg, _) => vec![arg.as_ref().clone()],
                other => panic!("expected a function scheme, got {other:?}"),
            }
        }
        // A single parameter: the scheme used to advertise `Double` while the
        // body was typed with `x : Int`.
        //
        // `Int` is `Con("Int", [])` — the LIFTED data type declared
        // `data Int = I# Int#` — never the internal `ValueTy::int_ty(&ctx.env)` leaf, which
        // is the same lifted type under the compiler's other spelling. The
        // assertion therefore compares by NAME: building the expectation
        // through the env keeps the two spellings from silently diverging, and
        // [`TypeEnv::is_int_ty`] is what a production site must ask instead of
        // matching the leaf.
        let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        assert_eq!(
            crate::types::ty::value_type_key(&env, &scheme_args("inc x :: Int -> Int = x + 1;")[0]),
            Some("Int".to_string())
        );
        // Multiple parameters: the scheme is CURRIED (one level per parameter),
        // matching the fragments — `f a b` IS `f a -> b` (Haskell 2010 §4.4.3.1)
        // and the execution system applies one argument per call. The flat list
        // this assertion used to demand described an n-ary function the runtime
        // does not have.
        let scheme_ty = |src: &str| {
            let toks = crate::lexer::tokenize(src).unwrap();
            let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
            let tp = infer_module(&prog, prog.mode).unwrap();
            match &tp.decl_schemes["f"].ty.vty {
                ValueTy::Thunk(arg, ret) => (arg.as_ref().clone(), ret.as_ref().clone()),
                other => panic!("expected a function scheme, got {other:?}"),
            }
        };
        // Compared by canonical NAME, because `Int` has two spellings: the
        // application `Con("Int", [])` the scheme actually carries (`data Int =
        // I# Int#`) and the internal `ValueTy::int_ty(&ctx.env)` leaf, which is the SAME
        // lifted type. Asserting the leaf would pin one spelling instead of the
        // type.
        let int_key = Some("Int".to_string());
        let (arg, ret) = scheme_ty("f a b :: Int -> Int -> Int = a + b;");
        assert_eq!(
            crate::types::ty::value_type_key(&env, &arg),
            int_key,
            "the outer level takes ONE parameter"
        );
        match ret {
            ValueTy::Thunk(inner_arg, _) => assert_eq!(
                crate::types::ty::value_type_key(&env, &inner_arg),
                int_key,
                "the inner level takes the second"
            ),
            other => panic!("expected a nested Thunk, got {other:?}"),
        }
    }

    #[test]
    fn forall_wrapped_constraint_context_defers_like_a_bare_one() {
        // Haskell 2010 spells the quantified form `forall i. C i => T`, which
        // puts the class context UNDER the binder. Both definition sites must
        // look through it: registration (so the body is typed under the given
        // constraint and specialized at call sites) and the eager inference
        // path that recognizes it.
        let sig = TypeExpr::TForall(
            vec!["i".into()],
            Box::new(TypeExpr::TConstrained(
                vec![("Ix".into(), "i".into())],
                Box::new(TypeExpr::TFunc(
                    vec![TypeExpr::TApp(
                        "Tuple2".into(),
                        vec![TypeExpr::TName("i".into()), TypeExpr::TName("i".into())],
                    )],
                    Box::new(TypeExpr::TName("Double".into())),
                )),
            )),
        );
        assert!(is_constrained_sig(&sig));
        assert_eq!(sig_constraints(&sig), [("Ix".to_string(), "i".to_string())]);
        // Registration recovers the formal parameters from the signature's
        // arity, exactly as for a bare `C i => T` signature.
        let decl = Decl::Eval {
            module: crate::types::ty::ModuleId::default(),
            name: "mk".into(),
            body: Expr::Lambda {
                param: Box::new(crate::ast::Param {
                    name: "p".into(),
                    span: Span::new(0, 0),
                    bang: false,
                }),
                body: Box::new(Expr::Ref(
                    "rangeSize".into(),
                    crate::types::ty::ModuleId::default(),
                    Span::new(0, 0),
                )),
                span: Span::new(0, 0),
            },
            where_decls: vec![],
            sig: Some(sig),
            bang: false,
            wrote_params: false,
            span: Span::new(0, 0),
        };
        // A MODULE IS THE UNIT OF SCOPE (§5.5.2), so the probe gets its own and
        // IMPORTS `Data.Ix` the way a source module would: `Ix` is chapter 14's
        // and the Prelude does not re-export it, so a declaration naming it in a
        // context is written in a module that imported that module.
        let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
        let probe_module = env.begin_named_module("<probe>");
        let ix = env
            .module_named("Data.Ix")
            .expect("the compiler registry carries `Data.Ix`");
        env.add_import(probe_module, ix);
        // The declaration carries its owner (§5.5.2), and the builder above has
        // no module to name — `register_decls`/`import_module` stamp it, so a
        // direct `register_decls_into` call must state it too.
        let mut decl = decl;
        decl.set_module(probe_module);
        env.register_decls_into(probe_module, std::slice::from_ref(&decl))
            .expect("the probe declaration must register");
        // The module's BODIES, beside the names it owns: a signature lives on
        // the DECLARATION, and `value_decl` (which `constrained_sig` projects)
        // reads it from here. `register_decls` does this for its own module;
        // a caller that names the module does it itself.
        if let Some(info) = env.modules.get_mut(&probe_module) {
            info.bodies = vec![decl.clone()];
        }
        let sig = env
            .constrained_sig("mk", probe_module)
            .expect("a forall-wrapped class context must register as constrained");
        // The registry holds the SIGNATURE; the λ-parameter comes from the
        // definition's own body on demand. Both must agree on the arity.
        assert!(matches!(
            sig,
            TypeExpr::TForall(_, _) | TypeExpr::TConstrained(_, _)
        ));
        let params = decl_head_params(&decl);
        assert_eq!(params.len(), 1, "the λ-parameter is recovered");
    }

    #[test]
    fn int_float_mismatch_errors() {
        // A `Double` field does not unify with an `Int` field type.
        assert!(ty_of("data P = P { f :: Int }; foo = P { f = 1.0 }").is_err());
    }

    #[test]
    fn actor_param_no_default_typechecks() {
        let t = ty_of(r"foo = if ?gain > 0.5 then 1.0 else 2.0").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn actor_param_with_default_typechecks() {
        // A `?name=default` actor param in a Buffer position keeps the
        // program's single signal output.
        let t = ty_of(r"foo = sine 440.0 ?gain=0.5 0.0").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::buffer_ty(&t.type_env, ValueTy::double_ty(&t.type_env))
        );
    }

    #[test]
    fn closed_top_level_local_is_caf() {
        // osc = sine 440 0.5 0  (0 input channels, 0 λ-params) -> CAF
        let typed = ty_with("osc = sine 440 0.5 0; foo = 0.5 * 0.5").unwrap();
        assert!(typed.type_env.is_caf("osc", typed.module));
    }

    #[test]
    fn open_block_is_not_caf() {
        // gain x = x * 0.5  (has a λ-param) -> macro, not CAF
        let typed = ty_with("gain x = x * 0.5; foo = gain 0.5").unwrap();
        assert!(!typed.type_env.is_caf("gain", typed.module));
    }

    #[test]
    fn function_with_params_is_not_caf() {
        // voice amp = osc * amp  (has a λ-param) -> not CAF
        //
        // `amp` is a SCALAR, so it reaches the buffer through the explicit
        // constructor (OD-69: a buffer is an ordinary value and nothing coerces
        // into it — `osc * amp` alone is now a type error, GHC-shaped).
        let typed = ty_with(
            "osc = sine 440 0.5 0; voice amp = bufferMul osc (bufferFromDouble amp); foo = voice 0.5",
        )
        .unwrap();
        assert!(typed.type_env.is_caf("osc", typed.module));
        assert!(!typed.type_env.is_caf("voice", typed.module));
    }

    #[test]
    fn data_record_constructor_infers_value_channel() {
        let t = ty_of(
            "data Point = Point { x :: Double, y :: Double }; foo = Point { x = 1.0, y = 2.0 }",
        )
        .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::Con(
                t.type_env.intern("Point"),
                t.type_env.tycon_owner_in("Point", t.module),
                vec![]
            )
        );
    }

    #[test]
    fn field_project_produces_float_value() {
        let t = ty_of(
            "data Point = Point { x :: Double, y :: Double }; p = Point { x = 1.0, y = 2.0 }; foo = p.x",
        )
        .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn sum_match_branches_on_constructor() {
        let t = ty_of(
            r"data Shape = Circle Double | Rect Double Double; foo = case Circle 1.0 of { Circle r -> r; Rect w h -> w; }",
        )
        .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn field_update_preserves_record_type() {
        let t = ty_of(
            "data Point = Point { x :: Double, y :: Double }; p = Point { x = 1.0, y = 2.0 }; foo = p.x := 3.0",
        )
        .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::Con(
                t.type_env.intern("Point"),
                t.type_env.tycon_owner_in("Point", t.module),
                vec![]
            )
        );
    }

    #[test]
    fn match_arms_must_be_value_expressions() {
        // A bare literal arm body is value-compatible (`Circle r -> 1.0`);
        // arms are value channels, so a bare literal is accepted.
        assert!(
            ty_of(r"data Shape = Circle Double; foo = case Circle 1.0 of { Circle r -> 1.0 }")
                .is_ok()
        );
    }

    #[test]
    fn match_scrutinee_must_be_value() {
        assert!(ty_of(r"data Shape = Circle Double; foo = case 3 of { Circle r -> r }").is_err());
    }

    #[test]
    fn match_arms_same_sum_type() {
        assert!(
            ty_of(r"data A = C Double; data B = C Int; foo = case C 1.0 of { C r -> r }").is_err()
        );
    }

    #[test]
    fn match_too_many_arm_bindings_is_error() {
        assert!(
            ty_of(r"data Shape = Circle Double; foo = case Circle 1.0 of { Circle r s -> r }")
                .is_err()
        );
    }

    #[test]
    fn guarded_match_arm_type_checks_and_is_non_exhaustive_alone() {
        // A guarded ctor arm (`Circle r | r > 0.0 => r`) type-checks its guard
        // as a Bool value, but a guarded arm does NOT cover its constructor for
        // exhaustiveness: without a wildcard the match must fail loudly, not
        // silently drop the guard.
        let res = ty_of_in(
            r"data Shape = Circle Double | Rect Double Double; foo = case Circle 1.0 of { Circle r | r > 0.0 -> r; };",
            Mode::Realtime,
        );
        let err = match res {
            Err(e) => e,
            Ok(_) => panic!("a guarded match without a wildcard must be non-exhaustive"),
        };
        let msg = format!("{err}");
        assert!(
            msg.contains("non-exhaustive"),
            "expected a non-exhaustive error, got: {msg}"
        );
        // A wildcard arm makes the guarded match exhaustive; the guard is
        // type-checked as a Bool value.
        assert!(ty_of(
            r"data Shape = Circle Double | Rect Double Double; foo = case Circle 1.0 of { Circle r | r > 0.0 -> r; _ -> 0.0; };"
        )
        .is_ok());
        // A non-Bool guard is a type error.
        let res = ty_of(
            r"data Shape = Circle Double | Rect Double Double; foo = case Circle 1.0 of { Circle r | r + 1.0 -> r; _ -> 0.0; };",
        );
        assert!(
            res.is_err(),
            "a non-Bool guard must be a compile error, not silently compiled"
        );
    }

    #[test]
    fn record_ctor_may_omit_a_field() {
        // GHC 9.10.3 ACCEPTS `Point { x = 1.0 }` for `data Point = Point { x, y }`
        // and reports `-Wmissing-fields`: the omitted field is bottom, a warning
        // rather than an error. rill has no `undefined`, so a construction that
        // needs the field refuses at LOWERING; typing it is legal.
        assert!(
            ty_of("data Point = Point { x :: Double, y :: Double }; foo = Point { x = 1.0 }")
                .is_ok(),
            "an omitted record field is a warning in GHC, not a type error"
        );
    }

    #[test]
    fn record_ctor_duplicate_field_is_error() {
        assert!(ty_of(
            "data Point = Point { x :: Double, y :: Double }; foo = Point { x = 1.0, x = 2.0, y = 3.0 }"
        )
        .is_err());
    }

    #[test]
    fn if_infers_bool_condition_and_branch_types() {
        let t = ty_of("foo = if 1.0 < 2.0 then 1.0 else 2.0").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
        assert!(ty_of("foo = if 1.0 then 1.0 else 2.0").is_err());
        assert!(ty_of("foo = if 1.0 < 2.0 then 1 else 2").is_ok());
        // GHC 9.10.3: the arms are unresolved `Num a`, so `default (Integer,
        // Double)` takes its FIRST entry — `Integer`, not `Int`.
        let t2 = ty_of("foo = if 1.0 < 2.0 then 1 else 2").unwrap();
        assert_eq!(
            t2.decl_schemes["foo"].ty.vty,
            ValueTy::builtin_ty(&t2.type_env, "Integer", vec![])
        );
    }

    #[test]
    fn scalar_match_infers_literal_patterns_and_totality() {
        let t = ty_of(r"foo = case 0 of { 0 -> 1.0; _ -> 2.0; }").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
        // A partial match is ⊥ in Haskell 2010 (§3.13), so `Complete` accepts
        // it; `Realtime` forbids ⊥ and refuses.
        assert!(ty_of(r"foo = case 0 of { 0 -> 1.0 }").is_ok());
        assert!(ty_of_in(r"foo = case 0 of { 0 -> 1.0 }", Mode::Realtime).is_err());
        let t2 = ty_of(r"foo = case true of { true -> 1.0; false -> 2.0 }").unwrap();
        assert_eq!(
            t2.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t2.type_env)
        );
    }

    #[test]
    fn bare_int_literal_scrutinee_infers_as_value() {
        // `match 0 of {...}`: a bare Int literal is a signal-rate channel in v1
        // but value-compatible in value positions (mirroring arm_result_vty).
        let t = ty_of(r"foo = case 0 of { 0 -> 1.0; _ -> 2.0; }").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
        // GHC 9.10.3: `case 0.0 of { 0.0 -> 1; _ -> 2 }` is `Integer` —
        // the arms' unresolved `Num a` takes `default (Integer, Double)`'s
        // FIRST entry, not `Int` (Task 7's stage 3).
        let t2 = ty_of(r"foo = case 0.0 of { 0.0 -> 1; _ -> 2; }").unwrap();
        assert_eq!(
            t2.decl_schemes["foo"].ty.vty,
            ValueTy::builtin_ty(&t2.type_env, "Integer", vec![])
        );
    }

    #[test]
    fn nested_cross_sum_ctor_pattern_infers() {
        // `Just (Left x)`: the nested `Left` constructor belongs to `Either`,
        // NOT `Maybe`. The sum context must be re-derived from the payload type
        // at each pattern level.
        let t = ty_of(r"foo = case Just (Left 2.0) of { Just (Left x) -> x; _ -> 0.0; }").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn nested_user_sum_ctor_pattern_infers() {
        // Same nesting for a USER sum: `Wrap (Foo x)` — `Foo` is looked up in
        // `Inner`, not `Outer`.
        let t = ty_of(
            r"data Inner = Foo Double; data Outer = Wrap Inner | Empty; foo = case Wrap (Foo 2.0) of { Wrap (Foo x) -> x; _ -> 0.0; }",
        )
        .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn type_after_data_resolves() {
        // Regression: the synonym is declared AFTER the data type that uses it.
        // Registration must be order-independent (two-phase: aliases first).
        let t =
            ty_of("data P = P { x :: Angles }; type Angles = Double; foo = P { x = 1.0 }").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::Con(
                t.type_env.intern("P"),
                t.type_env.tycon_owner_in("P", t.module),
                vec![]
            )
        );
    }

    #[test]
    fn newtype_after_data_resolves() {
        // The newtype is declared AFTER the data type that uses it. The field
        // must resolve to `Newtype("Hz")` (not `Data("Hz")`), so constructing
        // it requires the explicit `Hz 440.0` wrapper.
        let t = ty_of("data P = P { f :: Hz }; newtype Hz = Hz Double; foo = P { f = Hz 440.0 }")
            .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::Con(
                t.type_env.intern("P"),
                t.type_env.tycon_owner_in("P", t.module),
                vec![]
            )
        );
        // Newtypes are distinct wrappers: a bare Double does not satisfy a Hz
        // field (no automatic wrapping) — this is what the ordering fix buys
        // (a pre-fix `Data("Hz")` field would accept nothing, not even `Hz 440.0`).
        assert!(
            ty_of("data P = P { f :: Hz }; newtype Hz = Hz Double; foo = P { f = 440.0 }").is_err()
        );
    }

    #[test]
    fn chained_alias_resolves() {
        let t = ty_of("data P = P { f :: A }; type A = B; type B = Double; foo = P { f = 1.0 }")
            .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::Con(
                t.type_env.intern("P"),
                t.type_env.tycon_owner_in("P", t.module),
                vec![]
            )
        );
    }

    #[test]
    fn recursive_data_type_is_compile_error() {
        // The acyclic contract belongs to the REALTIME restriction (arena
        // capacity + RC soundness), not to the language. Haskell 2010 permits a
        // recursive `data`, so a program under the DEFAULT mode must compile
        // one — measured: this assertion failed the moment the default became
        // Haskell 2010. The test therefore asks for `realtime` EXPLICITLY; it
        // never measured the default, it measured the contract.
        let ty_of_realtime = |src: &str| -> Result<TypedModule, CompileError> {
            let src = format!("{{-# MODE realtime #-}}\nmodule Test where\n{src}");
            infer_module(
                &parse(&tokenize(&src).unwrap(), src.as_bytes()).unwrap(),
                Mode::Realtime,
            )
        };
        // A self-referential type would materialise an unbounded arena subtree
        // and exhaust the fixed capacity (spec §9.1 strict acyclicity).
        // OPEN DEFECT (measured 2026-11-14): the walk does not see the cycle
        // because a `data` field that names its own type is stored as a type
        // VARIABLE (`Var(1)`), not `Con("Chain", …)` — so `check_acyclic_name`
        // finds nothing to follow and every recursive `data` compiles. This
        // assertion is kept FAILING on purpose rather than deleted or softened:
        // v1's acyclic contract is a real guarantee (arena capacity + RC
        // soundness), and a test that passes under the wrong reading is not
        // evidence.
        assert!(ty_of_realtime(
            "data Chain = Cons Double Chain | End Double; foo = Cons 1.0 (End 2.0)"
        )
        .is_err());
        // ... and the SAME source under Haskell 2010 is accepted, which is the
        // half of the contract this test never stated.
        assert!(
            ty_of("data Chain = Cons Double Chain | End Double; foo = Cons 1.0 (End 2.0)").is_ok()
        );
    }

    #[test]
    fn recursive_newtype_is_compile_error() {
        assert!(ty_of("newtype A = A B; newtype B = B A; foo = A 1.0").is_err());
    }

    #[test]
    fn acyclic_data_type_still_compiles() {
        let t = ty_of(
            "data Point = Point { x :: Double, y :: Double }; foo = Point { x = 1.0, y = 2.0 }",
        )
        .unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::Con(
                t.type_env.intern("Point"),
                t.type_env.tycon_owner_in("Point", t.module),
                vec![]
            )
        );
    }

    #[test]
    fn lambda_def_infers_as_func() {
        // A bare Decl::Eval whose body is a lambda literal infers to a Func value
        // channel via the normal decl-body inference path.
        let t = ty_of(r"double = \x -> x; foo = double").unwrap();
        assert!(matches!(t.decl_schemes["foo"].ty.vty, ValueTy::Thunk(_, _)));
    }

    #[test]
    fn lambda_body_value_tuple_is_pair() {
        // `(x , x)` with a value λ-param is a channel tuple → `Tuple2`, a single
        // 0→1 value channel, so the lambda body is well-typed (the tuple no
        // longer parses as two signal channels).
        let t = ty_of(r"foo = \x -> (x , x)").unwrap();
        match &t.decl_schemes["foo"].ty.vty {
            ValueTy::Thunk(_, ret) => match ret.as_ref() {
                ValueTy::Con(name, _, _) => {
                    assert_eq!(name.as_str(&t.type_env), "Tuple2");
                }
                other => panic!("expected Tuple2 result, got {other:?}"),
            },
            other => panic!("expected Func type, got {other:?}"),
        }
    }

    #[test]
    fn value_channel_arithmetic_infers() {
        // double = fn x -> x * 2.0  -> lambda body is value arithmetic over
        // value params, inferred as Func([Double], [Double]).
        let t = ty_of(r"double = \x -> x * 2.0; foo = double").unwrap();
        match &t.decl_schemes["foo"].ty.vty {
            ValueTy::Thunk(arg, ret) => {
                assert_eq!(arg.as_ref(), &ValueTy::double_ty(&t.type_env));
                assert_eq!(ret.as_ref(), &ValueTy::double_ty(&t.type_env));
            }
            other => panic!("expected Func type, got {other:?}"),
        }
    }

    #[test]
    fn partial_application_types_as_remaining_func() {
        // add3 = add 3.0 (partial application of a two-arg lambda) types as
        // Func([Double], [Double]); fully applying it yields a Double.
        let t = ty_of(r"add = \a -> \b -> a + b; add3 = add 3.0; foo = add3").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::thunk(
                ValueTy::double_ty(&t.type_env),
                ValueTy::double_ty(&t.type_env)
            )
        );
        let t = ty_of(r"add = \a -> \b -> a + b; add3 = add 3.0; foo = add3 4.0").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn named_def_partial_application_types_as_func() {
        // add5 = add2 5.0 (partial application of a named decl) types as
        // Func([Double], [Double]).
        let t = ty_of("add2 a b = a + b; add5 = add2 5.0; foo = add5 2.0").unwrap();
        assert_eq!(
            t.decl_schemes["foo"].ty.vty,
            ValueTy::double_ty(&t.type_env)
        );
    }

    #[test]
    fn opaque_type_is_nameable_but_not_constructible() {
        // `data World;` declares a nameable type: a field/type-alias may
        // mention it — but nothing in source can CONSTRUCT one. `World {}` is
        // a compile-time error ("no constructors").
        // `Hnd` rather than `World`: `World` is a SEEDED name, owned by the
        // `Compiler` module, so a user `data World` is a §5.5.2 AMBIGUITY at
        // the use (measured: `Ambiguous occurrence 'World'`) — a different
        // rule, tested elsewhere. This test is about an opaque DECLARATION.
        let err = match ty_with("data Hnd; foo = Hnd {}") {
            Ok(_) => panic!("constructing an opaque type must be rejected"),
            Err(e) => e,
        };
        assert!(
            err.to_string()
                .contains("opaque type `Hnd` has no constructors"),
            "unexpected error: {err}"
        );
        assert!(
            ty_with("data Hnd; data Box = Box { w :: Hnd }; foo = 1.0").is_ok(),
            "an opaque type must be nameable in a type position"
        );
        assert!(
            ty_with("data Hnd; type Alias = Hnd; foo = 1.0").is_ok(),
            "an opaque type must be usable through a type alias"
        );
    }

    #[test]
    fn opaque_type_has_no_projection_or_patterns() {
        // An opaque value has no fields to project and no constructors to
        // match against: both are compile-time errors. The record wrapper
        // pins the binder's type so the projection/match is not deferred.
        let err = match ty_with(
            "data Hnd; data Box = Box { w :: Hnd }; name b = let v = b.w in v.name; foo = 1.0",
        ) {
            Ok(_) => panic!("projecting a field of an opaque type must be rejected"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("opaque type `Hnd` has no fields"),
            "unexpected error: {err}"
        );
        let err = match ty_with(
            "data H; data Box = Box { w :: H }; first b = let v = b.w in case v of { H -> 1.0 }; foo = 1.0",
        ) {
            Ok(_) => panic!("matching an opaque type's nonexistent constructor must be rejected"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("opaque type `H`"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn self_application_type_is_rejected() {
        // `f f` — self-application unifies `f`'s type with a `Func` whose
        // argument IS `f`, which would construct an infinite type. The
        // occurs-check must reject it with a clean type error (regression:
        // it recorded a cyclic binding and overflowed the stack).
        let res = ty_of(r"foo = \f -> f f");
        assert!(res.is_err());
    }

    #[test]
    fn collect_ref_names_walks_a_builtin_arguments() {
        // `collect_ref_names` feeds the complete-mode value-`rerate` of the
        // top-level decls a body REFERENCES. A reserved primitive has no callee
        // to resolve, but its ARGUMENTS are ordinary expressions that can name a
        // decl: an arm that stopped at the node left a mutual-recursion partner
        // on its signal-rate placeholder, so a value-demanding site inside the
        // argument failed.
        //
        // MEASURED: no program in the suite discriminates this at the public
        // surface (a partner reachable only through the argument compiles and
        // runs identically with and without the arm, because the retry only
        // re-rates schemes a later instantiation would have freshened anyway).
        // The walk is pinned here instead of pretending a golden value covers it.
        //
        // `__gcd` USED TO BE the witness, back when the parser bound its
        // spelling to an `Expr::Kernel` node that never passed through name
        // resolution. It is now an ordinary `Decl::Builtin` in `Compiler`
        // (§5.2), so inside the AST it is `Expr::Ref("__gcd")` and collecting it
        // is CORRECT — it really is a name there. The old assertion demanded the
        // opposite and so pinned a mechanism that no longer exists. What still
        // needs proving is the ERROR PATH (below); the walk itself is proved by
        // `h`, which appears ONLY as an argument.
        let src = r"f = __gcd (h 1) (h 2); h x = x; foo = f";
        let mut p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
        crate::add_import(&mut p, crate::tests::CATALOG_MODULE);
        let body = p.decl_named("f").unwrap().body();
        let mut refs = HashSet::new();
        collect_ref_names(body, &mut refs);
        assert!(
            refs.contains("h"),
            "a name used only inside a primitive's argument must be collected: {refs:?}"
        );
    }

    #[test]
    fn a_reserved_primitive_is_not_reachable_from_a_program() {
        // The §5.2 half of the same story, on the level where it is actually
        // enforced: `Compiler`'s `__`-prefixed declarations are reachable from
        // `prelude` (whose bodies call them) but NOT from a program, which never
        // imports `Compiler`.
        //
        // MEASURED on GHC 9.10.3 with `-XHaskell2010`: `__gcd 4 6` is `Variable
        // not in scope` unless `GHC.Exts` + `-XMagicHash` are used. The public
        // `gcd` is the program's spelling and it works.
        let err = ty_of("foo = __gcd 4 6;").expect_err("`__gcd` must not be reachable");
        assert!(
            err.to_string().contains("unknown identifier `__gcd`"),
            "unexpected error: {err}"
        );
        assert!(
            ty_of("foo = gcd 4 6;").is_ok(),
            "the PUBLIC `gcd` must stay reachable"
        );
    }
}
