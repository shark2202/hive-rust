# Rust migration plan: core (Python)

2 packages, 292 source files (93692 lines), 240 test files, 0 UI files, grouped into 47 units.

| Ready | Caution | Blocked | Keep in source language |
| ---: | ---: | ---: | ---: |
| 17 | 26 | 4 | 0 |

## Start here

Best first ports: safe to port (readiness) and worth porting (loops and string work, tests, size).

| # | Unit | Lines | Priority | Readiness | Tests | Bridge | Main risks |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- |
| 1 | `framework/agents/` | 251 | 81 | 84 | 1 | PyO3 | Hash iteration order (4); Dynamic typing (3); Exceptions (7) |
| 2 | `framework/trackerdb/` | 115 | 75 | 100 | 1 | PyO3 | Class inheritance (1); Exceptions (1) |
| 3 | `framework/credentials/catalog.py` | 138 | 73 | 76 | 0 | PyO3 | String offsets and slicing (1); Hash iteration order (1); Dynamic typing (5) |
| 4 | `framework/credentials/resolve.py` | 93 | 71 | 94 | 0 | PyO3 | Class inheritance (1); Number semantics (7); Exceptions (4) |
| 5 | `framework/credentials/key_storage.py` | 208 | 71 | 93 | 2 | PyO3 | Number semantics (6); Exceptions (5) |
| 6 | `framework/credentials/cli.py` | 173 | 70 | 84 | 1 | PyO3 | String offsets and slicing (2); Hash iteration order (1); Dynamic typing (1) |
| 7 | `framework/debugger/` | 87 | 68 | 100 | 0 | PyO3 | - |
| 8 | `framework/utils/` | 144 | 68 | 80 | 1 | PyO3 | Hash iteration order (1); Async and promises (3); Generators (2) |
| 9 | `framework/credentials/validation.py` | 498 | 65 | 55 | 1 | PyO3 | Hash iteration order (9); String offsets and slicing (2); Dynamic typing (6) |
| 10 | `codex_oauth.py` | 341 | 64 | 73 | 1 | PyO3 | Runtime changes to code (4); Concurrency (3); Dynamic typing (2) |

### `framework/agents/`

251 lines in 2 files, wave 2, priority 81, readiness 84, bridge **PyO3**.

- Import cycle with hive/, framework/debugger/, framework/maintenance/, framework/storage/, framework/tracker/, framework/tasks/, framework/tasks/tools/, framework/tools/, framework/sentinel/, framework/schemas/, framework/skills/, framework/pipeline/stages/, framework/pipeline/, framework/observability/, framework/loader/, framework/server/, framework/llm/, framework/orchestrator/, framework/agents/queen/nodes/, framework/agents/queen/, framework/host/, framework/credentials/validation.py, framework/credentials/local/, framework/credentials/key_storage.py, framework/credentials/template.py, framework/credentials/store.py, framework/credentials/storage.py, framework/credentials/aden/, framework/credentials/__init__.py, framework/agent_loop/internals/, framework/agent_loop/, framework/: port them together.
- Imports `framework/`: port it first, or port them together.
- 1 test file imports it directly.
- Hash iteration order x4: `framework/agents/discovery.py:138`, `framework/agents/discovery.py:158`, `framework/agents/discovery.py:179`
- Dynamic typing x3: `framework/agents/discovery.py:183`, `framework/agents/discovery.py:185`, `framework/agents/discovery.py:255`
- Exceptions x7: `framework/agents/discovery.py:76`, `framework/agents/discovery.py:97`, `framework/agents/discovery.py:144`
- Number semantics x7: `framework/agents/discovery.py:50`, `framework/agents/discovery.py:51`, `framework/agents/discovery.py:52`

### `framework/trackerdb/`

115 lines in 2 files, wave 0, priority 75, readiness 100, bridge **PyO3**.

- Leaf: imports no other unit.
- 1 test file imports it directly.
- Class inheritance x1: `framework/trackerdb/errors.py:33`
- Exceptions x1: `framework/trackerdb/errors.py:129`

### `framework/credentials/catalog.py`

138 lines in 1 file, wave 0, priority 73, readiness 76, bridge **PyO3**.

- 1 PyPI dependency not in the crate table: check it by hand.
- Leaf: imports no other unit.
- String offsets and slicing x1: `framework/credentials/catalog.py:89`
- Hash iteration order x1: `framework/credentials/catalog.py:71`
- Dynamic typing x5: `framework/credentials/catalog.py:27`, `framework/credentials/catalog.py:54`, `framework/credentials/catalog.py:76`
- Exceptions x4: `framework/credentials/catalog.py:14`, `framework/credentials/catalog.py:64`, `framework/credentials/catalog.py:120`
- Number semantics x2: `framework/credentials/catalog.py:60`, `framework/credentials/catalog.py:128`

### `framework/credentials/resolve.py`

93 lines in 1 file, wave 3, priority 71, readiness 94, bridge **PyO3**.

- Imports `framework/credentials/local/`, `framework/credentials/models.py`: port them first, or port them together.
- Class inheritance x1: `framework/credentials/resolve.py:32`
- Number semantics x7: `framework/credentials/resolve.py:15`, `framework/credentials/resolve.py:18`, `framework/credentials/resolve.py:19`
- Exceptions x4: `framework/credentials/resolve.py:83`, `framework/credentials/resolve.py:91`, `framework/credentials/resolve.py:97`
- Clock and random numbers x1: `framework/credentials/resolve.py:25`

### `framework/credentials/key_storage.py`

208 lines in 1 file, wave 2, priority 71, readiness 93, bridge **PyO3**.

- 1 PyPI dependency not in the crate table: check it by hand.
- Import cycle with hive/, framework/debugger/, framework/maintenance/, framework/storage/, framework/tracker/, framework/tasks/, framework/tasks/tools/, framework/tools/, framework/sentinel/, framework/schemas/, framework/skills/, framework/pipeline/stages/, framework/pipeline/, framework/observability/, framework/loader/, framework/agents/, framework/server/, framework/llm/, framework/orchestrator/, framework/agents/queen/nodes/, framework/agents/queen/, framework/host/, framework/credentials/validation.py, framework/credentials/local/, framework/credentials/template.py, framework/credentials/store.py, framework/credentials/storage.py, framework/credentials/aden/, framework/credentials/__init__.py, framework/agent_loop/internals/, framework/agent_loop/, framework/: port them together.
- Imports `framework/`, `framework/credentials/models.py`, `framework/credentials/storage.py`: port them first, or port them together.
- 2 test files import it directly.
- Number semantics x6: `framework/credentials/key_storage.py:37`, `framework/credentials/key_storage.py:131`, `framework/credentials/key_storage.py:155`
- Exceptions x5: `framework/credentials/key_storage.py:93`, `framework/credentials/key_storage.py:209`, `framework/credentials/key_storage.py:233`

## Order by package

Packages come after the workspace packages they use. Inside a package, port by wave: a unit's imports are in earlier waves.

### 1. aden-hive (`.`, portable, 236 test files)

| Wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 0 | `framework/trackerdb/` | ready | 115 | 100 | PyO3 | Class inheritance (1); Exceptions (1) |
| 0 | `framework/tools/queen_lifecycle/` | caution | 49 | 97 | PyO3 | Dynamic typing (2); Number semantics (3) |
| 0 | `hatch_build.py` | caution | 18 | 97 | PyO3 | Class inheritance (1) |
| 0 | `framework/utils/` | ready | 144 | 80 | PyO3 | Hash iteration order (1); Async and promises (3) |
| 0 | `antigravity_auth.py` | ready | 425 | 76 | PyO3 | Runtime changes to code (2); Dynamic typing (1) |
| 0 | `codex_oauth.py` | ready | 341 | 73 | PyO3 | Runtime changes to code (4); Concurrency (3) |
| 0 | `framework/host/playbook/` | blocked | 417 | 63 | PyO3 | Dynamic code (eval, new Function, computed import) (2); Async and promises (47) |
| 0 | `framework/global_db/` | ready | 546 | 57 | PyO3 | String offsets and slicing (1); Hash iteration order (1) |
| 2 | `framework/debugger/` | ready | 87 | 100 | PyO3 | - |
| 2 | `hive/` | ready | 166 | 94 | PyO3 | Hash iteration order (1); Reflection and prototypes (2) |
| 2 | `framework/agents/queen/nodes/` | ready | 600 | 85 | PyO3 | Hash iteration order (2) |
| 2 | `framework/agents/` | ready | 251 | 84 | PyO3 | Hash iteration order (4); Dynamic typing (3) |
| 2 | `framework/pipeline/` | ready | 260 | 79 | PyO3 | Async and promises (12); Class inheritance (2) |
| 2 | `framework/observability/` | ready | 294 | 69 | PyO3 | String offsets and slicing (1); Hash iteration order (1) |
| 2 | `framework/pipeline/stages/` | caution | 350 | 64 | PyO3 | Hash iteration order (1); Async and promises (13) |
| 2 | `framework/schemas/` | caution | 931 | 51 | PyO3 | String offsets and slicing (3); Class inheritance (31) |
| 2 | `framework/tasks/tools/` | caution | 936 | 42 | PyO3 | Hash iteration order (6); String offsets and slicing (1) |
| 2 | `framework/tracker/` | caution | 1067 | 21 | PyO3 | String offsets and slicing (6); Hash iteration order (3) |
| 2 | `framework/maintenance/` | caution | 1525 | 15 | PyO3 | Hash iteration order (20); String offsets and slicing (3) |
| 2 | `framework/storage/` | caution | 1685 | 13 | PyO3 | String offsets and slicing (4); Hash iteration order (1) |
| 2 | `framework/` | caution | 1583 | 8 | PyO3 | String offsets and slicing (7); Hash iteration order (2) |
| 2 | `framework/tasks/` | caution | 1509 | 7 | PyO3 | String offsets and slicing (6); Hash iteration order (6) |
| 2 | `framework/agent_loop/` | caution | 9098 | 0 | PyO3 | String offsets and slicing (64); Hash iteration order (49) |
| 2 | `framework/agent_loop/internals/` | caution | 3944 | 0 | PyO3 | String offsets and slicing (30); Hash iteration order (12) |
| 2 | `framework/agents/queen/` | caution | 4505 | 0 | PyO3 | Hash iteration order (44); String offsets and slicing (38) |
| 2 | `framework/host/` | caution | 9759 | 0 | PyO3 | String offsets and slicing (39); Hash iteration order (39) |
| 2 | `framework/llm/` | caution | 4864 | 0 | PyO3 | String offsets and slicing (28); Hash iteration order (7) |
| 2 | `framework/loader/` | blocked | 6854 | 0 | PyO3 | Hash iteration order (39); String offsets and slicing (12) |
| 2 | `framework/orchestrator/` | caution | 4360 | 0 | PyO3 | String offsets and slicing (26); Hash iteration order (26) |
| 2 | `framework/sentinel/` | caution | 1618 | 0 | PyO3 | String offsets and slicing (15); Hash iteration order (3) |
| 2 | `framework/server/` | blocked | 20231 | 0 | PyO3 | Hash iteration order (135); String offsets and slicing (59) |
| 2 | `framework/skills/` | caution | 3914 | 0 | PyO3 | Hash iteration order (9); String offsets and slicing (7) |
| 2 | `framework/tools/` | blocked | 5723 | 0 | PyO3 | Hash iteration order (45); String offsets and slicing (43) |

### 2. framework/credentials (`framework/credentials`, portable, 4 test files)

| Wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 0 | `framework/credentials/catalog.py` | ready | 138 | 76 | PyO3 | String offsets and slicing (1); Hash iteration order (1) |
| 0 | `framework/credentials/models.py` | caution | 300 | 71 | PyO3 | String offsets and slicing (1); Class inheritance (13) |
| 1 | `framework/credentials/provider.py` | caution | 211 | 92 | PyO3 | Class inheritance (3); Exceptions (2) |
| 2 | `framework/credentials/__init__.py` | ready | 139 | 96 | PyO3 | Exceptions (2) |
| 2 | `framework/credentials/template.py` | caution | 159 | 95 | PyO3 | Exceptions (3); Number semantics (1) |
| 2 | `framework/credentials/key_storage.py` | ready | 208 | 93 | PyO3 | Number semantics (6); Exceptions (5) |
| 2 | `framework/credentials/local/` | caution | 294 | 83 | PyO3 | Hash iteration order (2); Number semantics (9) |
| 2 | `framework/credentials/store.py` | caution | 659 | 70 | PyO3 | String offsets and slicing (1); Dynamic typing (3) |
| 2 | `framework/credentials/storage.py` | caution | 477 | 66 | PyO3 | Hash iteration order (1); Class inheritance (5) |
| 2 | `framework/credentials/validation.py` | ready | 498 | 55 | PyO3 | Hash iteration order (9); String offsets and slicing (2) |
| 2 | `framework/credentials/aden/` | caution | 1060 | 54 | PyO3 | String offsets and slicing (2); Class inheritance (7) |
| 3 | `framework/credentials/resolve.py` | ready | 93 | 94 | PyO3 | Class inheritance (1); Number semantics (7) |
| 3 | `framework/credentials/oauth2/` | caution | 1114 | 57 | PyO3 | Async and promises (10); Class inheritance (7) |
| 4 | `framework/credentials/cli.py` | ready | 173 | 84 | PyO3 | String offsets and slicing (2); Hash iteration order (1) |

## PyPI dependencies

| Package | Units | Rust | Fit | Note |
| --- | ---: | --- | --- | --- |
| `aden-tools` | 14 | ? | unknown |  |
| `litellm` | 4 | ? | unknown |  |
| `croniter` | 3 | ? | unknown |  |
| `gcu` | 3 | ? | unknown |  |
| `memory-tools` | 3 | ? | unknown |  |
| `mcp` | 2 | ? | unknown |  |
| `chart-tools` | 1 | ? | unknown |  |
| `commercial` | 1 | ? | unknown |  |
| `dotenv` | 1 | ? | unknown |  |
| `hatchling` | 1 | ? | unknown |  |
| `jsonschema` | 1 | ? | unknown |  |
| `mcp2cli` | 1 | ? | unknown |  |
| `pdfplumber` | 1 | ? | unknown |  |
| `psutil` | 1 | ? | unknown |  |
| `terminal-tools` | 1 | ? | unknown |  |
| `watchfiles` | 1 | ? | unknown |  |
| `pydantic` | 14 | serde, garde | partial | Validation errors will differ. |
| `yaml` | 3 | serde_yaml_ng, saphyr | partial | Round-tripping comments is not covered. |
| `cryptography` | 2 | ring, RustCrypto crates | partial |  |
| `pil` | 1 | image | partial |  |
| `httpx` | 9 | reqwest | good |  |
| `aiohttp` | 4 | reqwest | good |  |

## Blocked

- `framework/host/playbook/`: Uses dynamic code (eval, new Function or computed imports).
- `framework/loader/`: Uses dynamic code (eval, new Function or computed imports).
- `framework/server/`: Uses dynamic code (eval, new Function or computed imports).
- `framework/tools/`: Uses dynamic code (eval, new Function or computed imports).

## Risk guide

- **String offsets and slicing** (High): Rust slices strings at UTF-8 byte offsets that fall on character boundaries. Convert offsets from the source's indexing units as needed and test with non-ASCII text.
- **Regex features the `regex` crate lacks** (High): Lookaround, backreferences and the `y` flag are not in the `regex` crate. Use `fancy-regex` for those patterns, or rewrite them, and test them on non-ASCII text: `\w`, `\b` and case-insensitive matching differ between engines even where a pattern compiles. JS `/i` without `u` never matches a non-ASCII letter to an ASCII one, Rust `(?i)` does (`ſ` matches `s`, the Kelvin sign `K` matches `k`): write `(?i-u)` or compare with `eq_ignore_ascii_case`.
- **Regexes built at runtime** (High): Patterns come from data or config in JS syntax. Rust regex syntax differs, so user-visible behavior can change. Pin it with tests on real patterns.
- **Dynamic code (eval, new Function, computed import)** (High): eval, new Function and computed imports have no Rust equivalent. Keep this part in JS or replace it with an explicit registry.
- **Dynamic typing** (Medium): Values whose shape is checked at runtime need an explicit Rust enum or `serde_json::Value`.
- **Exceptions** (Low): Represent source exceptions with `Result`. Preserve the original exception type and message when errors cross the bridge.
- **Async and promises** (Medium): Promises become futures. Bridge with napi-rs `async fn` or `wasm-bindgen-futures`, or keep the async shell in JS and port the sync core.
- **Generators** (Medium): Lazy generators become iterators, or return a collected Vec across the bridge.
- **Class inheritance** (Medium): Class hierarchies become traits plus composition; `instanceof` checks become enums.
- **Reflection and prototypes** (Medium): Proxy, Reflect, Symbol and prototype tricks need a redesign, not a translation.
- **Number semantics** (Low): JS numbers are f64; bitwise ops truncate to i32; parseInt is lenient. Pick Rust integer types deliberately. Printing differs: `${n}` gives `1e+21`, `1e-7` and `0` for -0 where Rust's `{}` does not, so use `js::number_to_string`. `Math.round` rounds halves up (-2.5 gives -2), Rust's `round` away from zero: use `js::math_round`. `toFixed` rounds exact halves up ((2.5).toFixed(0) is "3"), Rust's `{:.0}` to even.
- **Integer width and overflow** (Medium): Python ints never overflow; C, Go and Java ints wrap or are undefined on overflow. Pick i64, i128 or a bignum crate deliberately, and use wrapping_* where the source wraps.
- **Division and modulo** (Medium): Python `//` and `%` floor toward negative infinity; Rust `/` and `%` truncate: use `div_euclid`/`rem_euclid` or explicit floor math. C division by zero is undefined.
- **Hash iteration order** (High): Set and map iteration order comes from the source language's hash function. A port cannot reproduce it: sort before output, or make the order part of the contract.
- **Concurrency** (Medium): Threads, goroutines and locks need a design in Rust (channels, Send/Sync), not a line-by-line translation; keep concurrency in the caller where possible.
- **Runtime changes to code** (High): Code that rewrites classes or modules at runtime has no Rust equivalent: keep it in the source language and port the stable parts.
- **Clock and random numbers** (Low): Results that depend on the time or on random numbers differ on every run, so a plain recording cannot pin them down. Record with `record --pin-clock` (TS/JS with the napi bridge, Python): `Date.now()`, `new Date()` and `Math.random` (`time.time`, `datetime.now` and `random`) then return fixed values during record, diff and gate, and the port reads the same ones from `src/port/pinned.rs` (`now_ms()`, `random()`, a documented mulberry32). Or pass the time and the seed in as parameters.

## Whole app

Shape: **server**.

| Entry point | Kind | Found from |
| --- | --- | --- |
| hive: `framework.cli:main` | cli | pyproject.toml scripts |
| hive-cred: `framework.credentials.cli:main` | cli | pyproject.toml scripts |
| `antigravity_auth.py` | server | `.listen(` at antigravity_auth.py:139 |
| `codex_oauth.py` | server | `HTTPServer(` at codex_oauth.py:227 |
| `framework/__main__.py` | cli | `if __name__ == "__main__"` at framework/__main__.py:5 |
| `framework/cli.py` | cli | `if __name__ == "__main__"` at framework/cli.py:101 |
| `framework/credentials/cli.py` | cli | `if __name__ == "__main__"` at framework/credentials/cli.py:218 |
| `framework/global_db/cli.py` | cli | `if __name__ == "__main__"` at framework/global_db/cli.py:153 |
| `framework/server/queen_mail_mcp.py` | cli | `if __name__ == "__main__"` at framework/server/queen_mail_mcp.py:65 |

### Every dependency

| Dependency | Declared | Used by | Rust | Fit | Note |
| --- | --- | --- | --- | --- | --- |
| `aden-tools` | no | 14 | ? | unknown |  |
| `litellm` | yes | 4 | ? | unknown |  |
| `croniter` | yes | 3 | ? | unknown |  |
| `gcu` | no | 3 | ? | unknown |  |
| `memory-tools` | no | 3 | ? | unknown |  |
| `mcp` | yes | 2 | ? | unknown |  |
| `chart-tools` | no | 1 | ? | unknown |  |
| `commercial` | no | 1 | ? | unknown |  |
| `dotenv` | no | 1 | ? | unknown |  |
| `hatchling` | no | 1 | ? | unknown |  |
| `jsonschema` | no | 1 | ? | unknown |  |
| `mcp2cli` | yes | 1 | ? | unknown |  |
| `pdfplumber` | no | 1 | ? | unknown |  |
| `psutil` | yes | 1 | ? | unknown |  |
| `terminal-tools` | no | 1 | ? | unknown |  |
| `watchfiles` | no | 1 | ? | unknown |  |
| `anthropic` | yes | 0 | ? | unknown |  |
| `fastmcp` | yes | 0 | ? | unknown |  |
| `pydantic` | yes | 14 | serde, garde | partial | Validation errors will differ. |
| `yaml` | no | 3 | serde_yaml_ng, saphyr | partial | Round-tripping comments is not covered. |
| `cryptography` | no | 2 | ring, RustCrypto crates | partial |  |
| `pil` | no | 1 | image | partial |  |
| `httpx` (also `aiohttp`) | yes | 10 | reqwest | good |  |

### Pieces, in port order

- wave 0: `antigravity_auth.py` (425 lines)
- wave 0: `codex_oauth.py` (341 lines)
- wave 0: `framework/credentials/catalog.py` (138 lines)
- wave 0: `framework/credentials/models.py` (300 lines)
- wave 0: `framework/global_db/` (546 lines)
- wave 0: `framework/host/playbook/` (417 lines)
- wave 0: `framework/tools/queen_lifecycle/` (49 lines)
- wave 0: `framework/trackerdb/` (115 lines)
- wave 0: `framework/utils/` (144 lines)
- wave 0: `hatch_build.py` (18 lines)
- wave 1: `framework/credentials/provider.py` (211 lines)
- wave 2: `framework/`, `framework/agent_loop/`, `framework/agent_loop/internals/`, `framework/agents/`, `framework/agents/queen/`, `framework/agents/queen/nodes/`, `framework/credentials/__init__.py`, `framework/credentials/aden/`, `framework/credentials/key_storage.py`, `framework/credentials/local/`, `framework/credentials/storage.py`, `framework/credentials/store.py`, `framework/credentials/template.py`, `framework/credentials/validation.py`, `framework/debugger/`, `framework/host/`, `framework/llm/`, `framework/loader/`, `framework/maintenance/`, `framework/observability/`, `framework/orchestrator/`, `framework/pipeline/`, `framework/pipeline/stages/`, `framework/schemas/`, `framework/sentinel/`, `framework/server/`, `framework/skills/`, `framework/storage/`, `framework/tasks/`, `framework/tasks/tools/`, `framework/tools/`, `framework/tracker/`, `hive/`, tangled: one piece (89608 lines)
- wave 3: `framework/credentials/oauth2/` (1114 lines)
- wave 3: `framework/credentials/resolve.py` (93 lines)
- wave 4: `framework/credentials/cli.py` (173 lines)

### Decisions for the user

**D1** (shape): The app is a server, entered through hive (framework.cli:main), hive-cred (framework.credentials.cli:main), antigravity_auth.py, codex_oauth.py, framework/__main__.py, framework/cli.py, framework/credentials/cli.py, framework/global_db/cli.py, framework/server/queen_mail_mcp.py. Port every entry point, in that shape?

> Yes: an axum front door (`app front-door`) takes the server over first

**D2** (blocked framework/host/playbook/): framework/host/playbook/ is blocked: Uses dynamic code (eval, new Function or computed imports). Rework that part in Rust, or keep the unit outside?

> Research the blocker first; then port it with the piece that uses it

**D3** (blocked framework/loader/): framework/loader/ is blocked: Uses dynamic code (eval, new Function or computed imports). Rework that part in Rust, or keep the unit outside?

> Research the blocker first; then port it with the piece that uses it

**D4** (blocked framework/server/): framework/server/ is blocked: Uses dynamic code (eval, new Function or computed imports). Rework that part in Rust, or keep the unit outside?

> Research the blocker first; then port it with the piece that uses it

**D5** (blocked framework/tools/): framework/tools/ is blocked: Uses dynamic code (eval, new Function or computed imports). Rework that part in Rust, or keep the unit outside?

> Research the blocker first; then port it with the piece that uses it

**D6** (dependency aden-tools): Which crate replaces aden-tools (used by 14 units)?

> Research it against primary sources into rust/research/aden-tools.md before porting what uses it

**D7** (dependency litellm): Which crate replaces litellm (used by 4 units)?

> Research it against primary sources into rust/research/litellm.md before porting what uses it

**D8** (dependency croniter): Which crate replaces croniter (used by 3 units)?

> Research it against primary sources into rust/research/croniter.md before porting what uses it

**D9** (dependency gcu): Which crate replaces gcu (used by 3 units)?

> Research it against primary sources into rust/research/gcu.md before porting what uses it

**D10** (dependency memory-tools): Which crate replaces memory-tools (used by 3 units)?

> Research it against primary sources into rust/research/memory-tools.md before porting what uses it

**D11** (dependency mcp): Which crate replaces mcp (used by 2 units)?

> Research it against primary sources into rust/research/mcp.md before porting what uses it

**D12** (dependency chart-tools): Which crate replaces chart-tools (used by 1 unit)?

> Research it against primary sources into rust/research/chart-tools.md before porting what uses it

**D13** (dependency commercial): Which crate replaces commercial (used by 1 unit)?

> Research it against primary sources into rust/research/commercial.md before porting what uses it

**D14** (dependency dotenv): Which crate replaces dotenv (used by 1 unit)?

> Research it against primary sources into rust/research/dotenv.md before porting what uses it

**D15** (dependency hatchling): Which crate replaces hatchling (used by 1 unit)?

> Research it against primary sources into rust/research/hatchling.md before porting what uses it

**D16** (dependency jsonschema): Which crate replaces jsonschema (used by 1 unit)?

> Research it against primary sources into rust/research/jsonschema.md before porting what uses it

**D17** (dependency mcp2cli): Which crate replaces mcp2cli (used by 1 unit)?

> Research it against primary sources into rust/research/mcp2cli.md before porting what uses it

**D18** (dependency pdfplumber): Which crate replaces pdfplumber (used by 1 unit)?

> Research it against primary sources into rust/research/pdfplumber.md before porting what uses it

**D19** (dependency psutil): Which crate replaces psutil (used by 1 unit)?

> Research it against primary sources into rust/research/psutil.md before porting what uses it

**D20** (dependency terminal-tools): Which crate replaces terminal-tools (used by 1 unit)?

> Research it against primary sources into rust/research/terminal-tools.md before porting what uses it

**D21** (dependency watchfiles): Which crate replaces watchfiles (used by 1 unit)?

> Research it against primary sources into rust/research/watchfiles.md before porting what uses it

**D22** (dependency anthropic): Which crate replaces anthropic (declared, no unit imports it)?

> Research it against primary sources into rust/research/anthropic.md before porting what uses it

**D23** (dependency fastmcp): Which crate replaces fastmcp (declared, no unit imports it)?

> Research it against primary sources into rust/research/fastmcp.md before porting what uses it

**D24** (dependency pydantic): pydantic maps to serde, garde only in part (used by 14 units; Validation errors will differ). Use it?

> Use serde, garde, and record cases for the behavior it does not cover

**D25** (dependency yaml): yaml maps to serde_yaml_ng, saphyr only in part (used by 3 units; Round-tripping comments is not covered). Use it?

> Use serde_yaml_ng, saphyr, and record cases for the behavior it does not cover

**D26** (dependency cryptography): cryptography maps to ring, RustCrypto crates only in part (used by 2 units). Use it?

> Use ring, RustCrypto crates, and record cases for the behavior it does not cover

**D27** (dependency pil): pil maps to image only in part (used by 1 unit). Use it?

> Use image, and record cases for the behavior it does not cover

**D28** (tangled units): framework/, framework/agent_loop/, framework/agent_loop/internals/, framework/agents/, framework/agents/queen/, framework/agents/queen/nodes/, framework/credentials/__init__.py, framework/credentials/aden/, framework/credentials/key_storage.py, framework/credentials/local/, framework/credentials/storage.py, framework/credentials/store.py, framework/credentials/template.py, framework/credentials/validation.py, framework/debugger/, framework/host/, framework/llm/, framework/loader/, framework/maintenance/, framework/observability/, framework/orchestrator/, framework/pipeline/, framework/pipeline/stages/, framework/schemas/, framework/sentinel/, framework/server/, framework/skills/, framework/storage/, framework/tasks/, framework/tasks/tools/, framework/tools/, framework/tracker/, hive/ import each other (89608 lines). Port them as one piece?

> Yes: one piece in wave 2, no glue between its parts

