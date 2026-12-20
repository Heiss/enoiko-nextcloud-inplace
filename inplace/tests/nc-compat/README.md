# nc-compat — does Enoiko answer like Nextcloud 35.0.4?

```sh
just inplace nc-compat                 # build, start PG + Enoiko on :8093, compare
just inplace nc-compat -k caldav       # one area (args go to pytest)
just inplace nc-compat-record          # re-record golden/ from the reference
```

| File | Role |
|---|---|
| `scenarios.py` | The requests clients send (desktop, Android, DAVx5/iOS, Notes, share sheet) |
| `normalize.py` | Reduces an answer to what a client depends on; the volatile-value lists live here |
| `test_diff.py` | Compares Enoiko's normalized answer with `golden/<scenario>/<account>.json` |
| `test_litmus.py` | litmus on `/remote.php/dav/files/<uid>/`, at least as good as Nextcloud |
| `known_gaps.toml` | Strict xfails: what does not match yet, and which roadmap item closes it |
| `occ_shim.py` | `occ` for both sides: real occ in the reference, REST admin API on Enoiko |
| `nc-reference.sh` | The pinned Nextcloud 35.0.4 reference container (image digest, app tarball sha256) |
| `report.py` | Regenerates `inplace/docs/progress/compat-baseline.md` from `known_gaps.toml` |
| `fixtures/users.json` | Accounts seeded on both sides; `Alice` is mixed-case on purpose |

## How a comparison works

1. Both sides get the same accounts (`occ_shim.py seed`), each with an app
   password, as a client configured through login flow v2 would have.
2. Every scenario runs as `bob` and as `Alice`. `{user}` in a path is the
   uid exactly as Nextcloud spelled it.
3. Each captured answer is reduced to: status code, a few named headers,
   and either the multistatus (href → prop → status/value, volatile values
   masked) or the JSON shape (keys and types, plus `exact_paths` values).
4. Enoiko's reduction must equal Nextcloud's. A mismatch prints a unified
   diff; `-` lines are Nextcloud.

## Changing the suite

* **New scenario:** add it to `scenarios.py`, run `just inplace
  nc-compat-record`, commit the new golden files. If Enoiko does not match
  yet, add a `known_gaps.toml` entry naming the roadmap item, then run
  `python3 report.py`.
* **Gap closed:** pytest fails with `XPASS(strict)`. Delete the entry, run
  `python3 report.py`, commit both with the fix.
* **Volatile value:** only add to `VOLATILE_PROPS` / `VOLATILE_JSON_KEYS`
  with a comment saying why no client depends on the value. Widening those
  lists hides differences.
* **Reference bump:** change the pins in `nc-reference.sh`, re-record, and
  review the golden diff as a spec change.

Recording twice in a row must produce identical golden files; if it does
not, a value is volatile and the normalizer is missing it.
