# Mechanical verification (all crates)

- Date: 2026-11-30 00:17:36
- Commit: 300947c

## hive-agentloop
```
# Verification: hive-agentloop

- Date: 2026-11-30 00:17:36
- Commit: 300947c

PASS  V0 workspace metadata loads
FAIL  V1a cargo fmt --check
FAIL  V1b cargo clippy -D warnings
FAIL  V2a cargo test (79 passed, 27s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: FAIL
```

## hive-cli
```
# Verification: hive-cli

- Date: 2026-11-30 00:18:29
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (5 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-conf
```
# Verification: hive-conf

- Date: 2026-11-30 00:18:30
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (15 passed, 0s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-credentials
```
# Verification: hive-credentials

- Date: 2026-11-30 00:18:31
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (87 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-eventbus
```
# Verification: hive-eventbus

- Date: 2026-11-30 00:18:33
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (0 passed, 1s)
FAIL  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: FAIL
```

## hive-foundation
```
# Verification: hive-foundation

- Date: 2026-11-30 00:18:36
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (47 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-home
```
# Verification: hive-home

- Date: 2026-11-30 00:18:37
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (0 passed, 0s)
FAIL  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: FAIL
```

## hive-llm-transport
```
# Verification: hive-llm-transport

- Date: 2026-11-30 00:18:38
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (83 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-llm
```
# Verification: hive-llm

- Date: 2026-11-30 00:18:40
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (115 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-mcp
```
# Verification: hive-mcp

- Date: 2026-11-30 00:18:41
- Commit: 300947c

PASS  V0 workspace metadata loads
FAIL  V1a cargo fmt --check
FAIL  V1b cargo clippy -D warnings
FAIL  V2a cargo test (0 passed, 0s)
FAIL  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: FAIL
```

## hive-memory
```
# Verification: hive-memory

- Date: 2026-11-30 00:18:42
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (71 passed, 0s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-ratelimit
```
# Verification: hive-ratelimit

- Date: 2026-11-30 00:18:44
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (65 passed, 2s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-schemas
```
# Verification: hive-schemas

- Date: 2026-11-30 00:18:46
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (56 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-session
```
# Verification: hive-session

- Date: 2026-11-30 00:18:48
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (15 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-skills
```
# Verification: hive-skills

- Date: 2026-11-30 00:18:51
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (464 passed, 8s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-storage
```
# Verification: hive-storage

- Date: 2026-11-30 00:19:00
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (139 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-tasks
```
# Verification: hive-tasks

- Date: 2026-11-30 00:19:02
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (79 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-tools
```
# Verification: hive-tools

- Date: 2026-11-30 00:19:04
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (144 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-tracker
```
# Verification: hive-tracker

- Date: 2026-11-30 00:19:06
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (139 passed, 6s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-triggers
```
# Verification: hive-triggers

- Date: 2026-11-30 00:19:15
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (59 passed, 0s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

## hive-types
```
# Verification: hive-types

- Date: 2026-11-30 00:19:17
- Commit: 300947c

PASS  V0 workspace metadata loads
PASS  V1a cargo fmt --check
PASS  V1b cargo clippy -D warnings
PASS  V2a cargo test (2 passed, 1s)
PASS  V2b at least one test
PASS  V2c suite finished within 180s
PASS  V3 no todo!/unimplemented!
PASS  V4 no unsafe blocks
PASS  V5 lib.rs carries a Trace header
PASS  V6 Cargo.toml inherits workspace settings

MECHANICAL VERDICT: PASS (semantic checks V7-V10 still required)
```

