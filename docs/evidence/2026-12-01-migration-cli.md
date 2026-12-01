# 证据：MIG-01/06 真实 `~/.hive` CLI 对照（2026-12-01）

环境：`HOME=/Users/mac`，真实 `~/.hive`（Python 生产数据）；Python 上游 `./hive`（仓库根）
与 Rust `hive_rust/rust/target/debug/hive` 交替执行同一只读命令，stdout 逐字节 diff。

| 命令 | 退出码（py/rs） | 结果 |
| --- | --- | --- |
| `hive queen list --json` | 0/0 | **逐字节一致**（修复 REG-121 键序后） |
| `hive colony list --json` | 0/0 | **逐字节一致** |
| `hive mcp list --json` | 0/0 | **逐字节一致** |
| `hive session list --json` | 0/0 | 仅 `uptime_seconds` 浮点因采样时刻不同（REG-123）；其余逐字节一致 |
| `hive skill list --json` | 0/0 | 归一化 `location` 后**逐字节一致**；195 个技能名/描述/顺序一致；20 个内置技能 `location` 指向 Rust 打包缓存（`~/.hive/cache/skills/bundled/...`），上游指向源码树（REG-124） |
| `hive janitor status --json` | 2/2 | 参数错误输出一致 |

修复：
- `hive-cli::util::json_pretty` / `json_compact`：Python `ensure_ascii=True` 与非 ASCII
  代理对转义；compact 使用 Python 默认分隔符（`, ` / `: `）。覆盖 queen/session/skill 等
  全部 CLI JSON 输出。
- `hive-cli::queen::catalog_entry`：`custom` 置于 `portrait` 之前，匹配上游键序。

复跑：
```sh
cd /Users/mac/hive
./hive queen list --json > /tmp/py.json
hive_rust/rust/target/debug/hive queen list --json > /tmp/rs.json
diff -q /tmp/py.json /tmp/rs.json
# skill 列表：归一化 location 后比较
```

## 自动化对照（`scripts/migration-check.py`）

```sh
cd /Users/mac/hive/hive_rust
uv run --no-project python scripts/migration-check.py \
  --python /Users/mac/hive/hive --rust rust/target/debug/hive
# PASS hive queen list --json
# PASS hive colony list --json
# PASS hive mcp list --json
# PASS hive session list --json
# PASS hive skill list --json
# migration-check: PASS (5/5)
```

归一化规则：`uptime_seconds` 等时间值（REG-123）；内置技能 `location` 路径（REG-124）。

## MIG-09 双向写入对照（HIVE_HOME 副本）

```sh
rsync -a --exclude cache --exclude lsp-servers ~/.hive/ /tmp/hive-mig/
export HIVE_HOME=/tmp/hive-mig
# Rust 写 → Python 读
rust/hive skill fork hive.error-recovery --name mig-rust-fork --json --yes
./hive skill list --json | jq ...   # 含 mig-rust-fork
# Python 写 → Rust 读
./hive skill fork hive.error-recovery --name mig-py-fork --json --yes
rust/hive skill list --json | jq ...  # 含 mig-py-fork
# Rust 删除 → Python 读
rust/hive skill remove mig-py-fork --json
rust/hive skill remove mig-rust-fork --json
./hive skill list --json   # 两者均不存在
```

结果：双向可见、删除同步。修复 REG-127：`skill remove` 曾因 dispatch 访问未定义的
`project-dir` 触发 clap panic（`hive-cli::flag*` 已改为 `try_get_*`，全命令安全）。

## MIG-03：凭据目录（2026-12-01 补充）

- `scripts/gen-credential-specs.py` 从上游 AST 生成 114 条 `CREDENTIAL_SPECS`
  （`contracts/credential-specs.json` + `specs_generated.rs`，ADR-026）。
- 真实 `~/.hive`：
  ```
  hive-cred browse --json        # Python 5115 B == Rust 5115 B（逐字节）
  hive-cred inspect slack --json # 一致
  hive-cred inspect cloudflare --json  # 一致（name=cloudflare, credential_id=cloudflare_api_token）
  hive-cred inspect airtable_pat --json # 一致
  ```
- 本地加密后端（真实 `~/.hive/credentials` 实际使用）：`inspect` 读取同一存储与上游一致；
- 仍待：aden/remote 等云后端（离线不可验，需人工）。

## MIG-05：colony 元数据双跑（2026-12-01）

```sh
HIVE_HOME=/tmp/mig-colony
# Python 写
uv run --project /Users/mac/hive python -c "from framework.host.colony_metadata import update_colony_metadata; update_colony_metadata('mig-colony', {...})"
# Rust 读
rust/target/debug/hive colony info mig-colony --json   # 与 Python 输出逐字节一致
# Rust 删（上游同无 --json）
rust/target/debug/hive colony delete mig-colony -y
./hive colony list --json   # [] ；Rust list 亦 []
```

结论：colony `metadata.json` 双向读写一致；`delete` 后两侧列表同步。`--json` 差异确认与上游一致（上游 delete 无该参数）。

## MIG-05/09：冷会话列表与浮点精度（2026-12-01）

- 用 Python `/api/sessions` 在临时 `HIVE_HOME` 创建会话，磁盘写入
  `queens/<queen>/sessions/<id>/…`。
- Python 与 Rust `session list --cold --json` 对比：初版仅 `last_active_at`
  末位不同（`.8419685` vs `.8419683`）——`serde_json` 默认浮点解析存在 1 ULP 误差。
- 启用 `serde_json` 的 `float_roundtrip` 后两侧**逐字节一致**（REG-136）。

## MIG-09：会话双向创建（2026-12-01）

- Python 创建会话 → Rust `session list --cold --json` 逐字节一致（浮点已修 REG-136）。
- Rust `POST /api/sessions` 创建会话：初版未写 `{session}/meta.json`，冷列表回退目录
  mtime，与 Python 读取不一致。修复后 Rust 写入
  `{"queen_id","created_at","phase"}`；同一临时 HOME 下 Python 与 Rust 冷列表**逐字节一致**。

## 自动对照扩展（7/7）

`scripts/migration-check.py` 现覆盖：`queen/colony/mcp/session list`、
`session list --cold`、`skill list`、`hive-cred browse`（自动解析两套二进制）。
实测 `migration-check: PASS (7/7)`。

## MIG-03：本地凭据面板写入（2026-12-01）

- Rust `POST /api/credentials/local {"credential_id":"slack","account":"work","keys":{"SLACK_BOT_TOKEN":"xoxb-test"}}`
  → 201；文件 `credentials/credentials/slack_work.enc` 与 `metadata/index.json` 落盘。
- Rust `hive-cred inspect slack --json` 可见 account（provider/alias/source/status）。
- Python（共享 `secrets/credential_key`）`EncryptedFileStorage.load("slack/work")` 成功解密，
  读到 `SLACK_BOT_TOKEN=xoxb-test`。
- Python 面板写入（health check 失败时 status=failed）→ Rust `hive-cred inspect/browse` 读取一致。
- 注：健康检查器（aden_tools）未注入时 Rust 以 status=unknown 保存（REG-141）。

## MIG-03：凭据跨语言写读脚本（2026-12-01）

`scripts/mig-credential-roundtrip.py`：
Rust `POST /api/credentials/local`（slack/work）→ Python 用共享
`secrets/credential_key` `EncryptedFileStorage.load` 解密成功 →
Python `LocalCredentialRegistry.save_account`（hubspot/team）→ Rust
`hive-cred inspect hubspot --json` 可见、`browse` 同时列出 slack/hubspot。
实测 `mig-credential-roundtrip: PASS`。

## MIG-05：queen memory `log.jsonl` 双向（2026-12-01）

`scripts/mig-memory-roundtrip.py`：Python `memory_log.write`（notes.md）→ Rust
`hive_memory::log::history` 读到 Python 条目并 `write` 新条目（author=queen）→
Python 读回 frontmatter `author: queen` 与 `log.jsonl` 新条目。实测
`mig-memory-roundtrip: PASS`。

## 发布二进制（darwin/arm64，2026-12-01）

`cargo build --release -p hive-app` exit 0：

- `rust/target/release/hive` 15 MB，Mach-O arm64，`--version` → `hive 1.0.15`
- `rust/target/release/hive-cred` 1.4 MB
- sha256（hive 前 20 位）：`1c260508ce615432939e`

REL-04 仅完成 darwin/arm64；linux/windows 与 GitHub Release 仍待 CI（token 需 `workflow` scope）。
