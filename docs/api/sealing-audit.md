# Sealing audit

Every public enum that is not `#[non_exhaustive]` and every public trait
without a `Sealed` supertrait, from the public-API snapshots in
`docs/api/crates/` (Task 1.12). Adding a variant to such an enum, or a
method to such a trait, breaks users; each item here has a decision:

- `exhaustive` — complete by design (a new case would be a breaking change
  anyway, as with `PointerPhase`);
- `open` — users implement it, so it stays unsealed;
- `pending` — not yet decided.

`tools/ratchets/sealing.py` fails on an unsealed item with no row here, and
on a row whose item is no longer unsealed. Change a decision by editing its
row; seal an item by marking it `#[non_exhaustive]` or adding the `Sealed`
supertrait, then remove its row (`--update`).

| Item | Kind | Decision | Why |
|---|---|---|---|
