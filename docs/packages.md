# Capability packages and feature kits

`PLAN.md` Milestone 52 (`C71`, `C57-3`). A community crate can add a
capability to any application: a service, or a control's native half, with
code for each backend. It needs no fork of the framework and no global
registry. This page covers what such a package declares, how an
application installs it, and how the tool checks it.

## Writing a package

A package implements `rustnative_core::package::CapabilityPackage`:

```rust
impl CapabilityPackage for BatteryPackage {
    type Service = Box<dyn BatteryService>;

    fn manifest(&self) -> PackageManifest {
        PackageManifest::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), &["windows", "headless"], ">=0.1, <0.2")
    }

    fn build(&self, scope: ScopedServices, backend: &str) -> Option<Self::Service> {
        match backend {
            "windows" => Some(Box::new(WindowsBattery)),
            "headless" => Some(Box::new(Fixed(/* … */))),
            _ => None,
        }
    }
}
```

The manifest, which `PackageManifest::needs(grant)` extends, declares:

- **the backends it has code for**;
- **the framework versions it works with** (`>=0.1, <0.2`, or `0.1`,
  which Cargo reads as `^0.1`);
- **the grants it needs**.

`build` receives a `ScopedServices` that holds only those grants, and
Milestone 51 enforces them at each call.

The same facts go in the package's `Cargo.toml`, where `rustnative add`
and the index read them:

```toml
[package.metadata.rustnative]
schema = 1
contract = "BatteryService"
backends = ["windows", "headless"]
framework = ">=0.1, <0.2"
grants = []
```

`examples/package-battery` is a complete package, written as a third party
would write it. Its test checks that the `Cargo.toml` table and the
manifest agree.

## Installing a package

```rust
let services = Services::default().install(&BatteryPackage, "windows")?;
let battery = services.package::<Box<dyn BatteryService>>("package-battery");
```

`install` checks, in order, that:

1. the package has code for this backend;
2. the framework version is in its range;
3. the package built its service here.

If a check fails, `install` returns a `PackageError` with the reason. Its
service is kept under the package's name in these services, never in a
process-wide registry, so two applications (or two tests) in one process
do not see each other's packages.

## The tool

```sh
rustnative search battery              # the index: what each package does, and whether it fits
rustnative add path/to/package-battery # read its metadata, check it, and add the dependency
rustnative add package-battery         # the same, from the index
```

`add` refuses a package that has no code for the project's backends
(`[style] targets` in `rustnative.toml`, else this machine's platform) or
does not accept this framework version, and says which. It also prints
the grants the package asks for.

## The index

An index is a JSON object. The tool ships one,
`crates/rustnative/src/packages.json`, and `--index <file>` names
another, such as an organization's own:

```json
{
  "schema": 1,
  "packages": [{
    "name": "package-battery",
    "version": "0.1.0",
    "description": "The machine's battery and power source",
    "contract": "BatteryService",
    "backends": ["windows", "headless"],
    "framework": ">=0.1, <0.2",
    "grants": []
  }]
}
```

`schema` is the version of the index, and of the table in `Cargo.toml`. It
may be left out, which means 1; the tool refuses any other by its number.

## Feature kits

`rustnative generate kit auth|admin|commerce` writes working, tested code
into the project's `src/kits/`, on the server application model
(Milestone 49). The code is the project's to change:

- **auth**: sign-up, sign-in, sign-out, and `/auth/me`.
  - Argon2id password hashes, and sealed session cookies.
  - The request-forgery token on every change.
  - The same answer, after the same work, for an unknown name and a
    wrong password.
  - Signing in issues a new session id. Signing out, or signing in
    again, revokes the old session, so a copied cookie stops working too.
  - Every request checks the signed-in account against the database. A
    deleted account's sessions end at once, and its id is never reused.
  - Signing up never makes an administrator. Grant the first one once,
    from the command line: `rustnative db grant-admin <database> <name>`.
- **admin**: the generated admin surface over the database, for
  administrators only. The policy reads the database on every request,
  so a grant or a demotion counts at once. When the database cannot be
  read nobody gets in, and the answer is a `500`, not a `403`. It builds
  on `auth`.
- **commerce**: a catalogue, and a checkout that validates each receipt
  on the server before recording the entitlement. It sells through the
  portable `CommerceService`, starting on `FakeStore`. Checkout and
  `/store/owned` belong to the signed-in account. It builds on `auth`.

The kits' sources are compiled and tested in this repository as
`examples/kits`, exactly as `generate` writes them.

### Security advisory and migration notes for kits generated before these changes

`generate` writes a kit once. It never rewrites a file that is already in
`src/kits/`, so a project that generated a kit earlier still has the old
code. Either delete `src/kits/auth.rs` (and `admin.rs`, `commerce.rs`)
and run `rustnative generate kit …` again, or make these edits by hand.

- **Security: the old auth kit makes the first account to sign up an
  administrator.** Whoever reaches `/auth/sign-up` first on a new
  deployment can read and change every table through `/admin`. In
  `src/kits/auth.rs`, `sign_up`, change the insert to
  `INSERT INTO accounts (name, password_hash) VALUES (?1, ?2)` (drop the
  `admin` column and its `NOT EXISTS (SELECT 1 FROM accounts)` value), and
  return `admin: false`. In `src/kits/admin.rs`, make `Admins::allows` read
  `SELECT admin FROM accounts WHERE id = ?1` from the database instead of
  `account.admin`. Then check who administers a deployed database:
  `SELECT name FROM accounts WHERE admin;`. Demote anyone you did not
  choose (`UPDATE accounts SET admin = 0 WHERE name = '…';`) and grant
  your administrator with `rustnative db grant-admin <database> <name>`.
- **Signed-out sessions** are now ended by the server crate, in the table
  `_ended_sessions`. `auth::routes` returns a `Result`, and the kit's own
  `signed_out` table is not used: drop it after the longest session has
  expired (12 hours). An old kit goes on working with its own.
- **The admin surface** hides `password_hash`, and each column whose name says
  that it holds a secret (`docs/server.md`): `hiding(&["password_hash"])` can
  go, and `Admin::showing` shows a column that is none. The admin kit's
  `admin::routes` returns a `Result`: add `?`. With a database it could not
  read, it served an admin surface with no tables.
- **Rotate the session key** passed to `auth::routes` after upgrading.
  Cookies sealed before the upgrade then stop opening, including any that
  carry an old `admin: true` or an id a new account could reuse before the
  table is rebuilt below.
- **Deleted accounts.** The old kit kept a deleted account's sessions
  valid, and SQLite could give its id to the next account. Regenerate the
  auth kit for the per-request account check, and recreate `accounts`
  with `id INTEGER PRIMARY KEY AUTOINCREMENT`. Run this block first, and
  the entitlements block below after it. Foreign keys stay off while a
  table is rebuilt; with them on, dropping `accounts` would delete every
  entitlement through `ON DELETE CASCADE`:

  ```sql
  PRAGMA foreign_keys = OFF;
  BEGIN;
  CREATE TABLE accounts_new (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      name TEXT NOT NULL UNIQUE,
      password_hash TEXT NOT NULL,
      admin INTEGER NOT NULL DEFAULT 0
  );
  INSERT INTO accounts_new (id, name, password_hash, admin)
      SELECT id, name, password_hash, admin FROM accounts;
  DROP TABLE accounts;
  ALTER TABLE accounts_new RENAME TO accounts;
  COMMIT;
  PRAGMA foreign_keys = ON;
  ```

- **Commerce routes.** `/store/:buyer/checkout` and `/store/:buyer/owned`
  are now `/store/checkout` and `/store/owned`, for the signed-in
  account only. Clients drop the buyer from the path and send the
  session cookie.
- **Commerce table.** `entitlements.buyer TEXT` is now
  `entitlements.account INTEGER`, the account's id, deleted with the
  account. `CREATE TABLE IF NOT EXISTS` keeps an old table as it was, so
  migrate it before running the new code. Rows whose buyer names no
  account are dropped. Run it after the accounts block above:

  ```sql
  PRAGMA foreign_keys = OFF;
  BEGIN;
  CREATE TABLE entitlements_new (
      account INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
      product TEXT NOT NULL,
      transaction_id TEXT NOT NULL UNIQUE
  );
  INSERT INTO entitlements_new (account, product, transaction_id)
      SELECT accounts.id, entitlements.product, entitlements.transaction_id
      FROM entitlements JOIN accounts ON accounts.name = entitlements.buyer;
  DROP TABLE entitlements;
  ALTER TABLE entitlements_new RENAME TO entitlements;
  COMMIT;
  PRAGMA foreign_keys = ON;
  ```
