# Verification: hive-credentials

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `88491e2`
- Upstream: `framework/credentials/`（models、catalog、key_storage、storage、template、validation、store、provider）
- Reference: `go_hive/go-hive/internal/credentials/`（models、fernet、storage、store）
- 契约：Fernet 令牌格式、`.enc` 文件、`metadata/index.json`、`EnvVarStorage` 只读错误、校验错误文本

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-credentials -- --check` rc=0；clippy rc=0（`/tmp/final-clippy-hive-credentials.log`） |
| V2 测试 | PASS | `cargo test -p hive-credentials` rc=0：`87 passed; 0 failed` |
| V3 无桩 | PASS | 非测试源码无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs` 含 `#![forbid(unsafe_code)]`；无 unsafe 块 |
| V5 追踪标注 | PASS | `src/lib.rs:1-10` 标注 `Trace: DATA-09/DATA-10` 与上游/参考 |
| V6 行为抽检 | PASS | 见「抽检的行为」（Fernet 黄金向量、TTL、存储互操作、索引、路径、模板、校验） |
| V7 错误路径 | PASS | 解密失败 → `CredentialError::Decryption("Failed to decrypt credential '<id>': …")`（`storage.rs:431-440`）；只读后端 save/delete → `ReadOnly` 且文本与上游一致（`storage.rs:514-518, 627-649`）；refresh 失败按 `raise_on_refresh_failure` 升级（`store.rs:472-527`） |
| V8 契约 | PASS（1 处格式差异记录） | 与 Python `cryptography.fernet` **双向互操作**（见下）；`index.json` 为派生只读产物，Rust 额外尾换行/未转义 UTF-8/排序键（REG-022），`json.load` 语义等价 |
| V9 无自证 | PASS | 用独立安装的 `cryptography==43.*` 重算黄金向量与 TTL；用 Python 写 `.enc` → Rust 读、Rust 写 → Python 读 |
| V10 清晰性 | PASS | 命名符合 GLOSSARY（`CredentialStore`、`Fernet`、`CredentialProvider`、`SecretString`）；`SecretString::Debug` 打码 |

## 抽检的行为

| 上游（Python） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| Fernet 线格式：`0x80 | ts u64BE | IV16 | AES-128-CBC/PKCS7 | HMAC-SHA256 32`，URL-safe base64；`signing=raw[..16]`、`encryption=raw[16..]` | `fernet.rs:62-217` | `decrypts_python_golden_token`（Python 生成 token）、`encrypts_python_fixed_iv_vector_byte_for_byte`（固定 IV 字节级）、`writes_fernet_layout_with_padded_base64`、`roundtrips_empty_ascii_long_and_unicode`、`rejects_tampering` | **独立重算一致**：`cryptography 43` 解密两个黄金向量成功；Rust 固定 IV 输出与其逐字节相同 |
| `Fernet.decrypt(ttl=…)`：过期 → `InvalidToken`；`ttl=0` 同样拒绝过期令牌 | `fernet.rs:160-189` TTL 先于签名校验 | `enforces_ttl_and_zero_ttl_skips_age_check`（断言 `Expired`） | 一致（用 `cryptography 43` 实测 `ttl=0 → InvalidToken`） |
| `EncryptedFileStorage`：`.enc` 存明文 JSON（SecretStr 解包）、`_cred_path` 将 `/ \ ..` 转 `_`、`metadata/index.json` 无 secret | `storage.rs:258-263`（路径）、`405-441`（加解密）、`301-348`（索引） | `encrypted_storage_writes_secret_free_index`、`encrypted_storage_sanitizes_path_traversal`、`encrypted_storage_reports_decryption_errors`；**跨语言**：Python 写 `py_cred` → Rust 读回 `oauth2/google/access_token=py-token-123`；Rust 写 `rust_cred` → Python 读回 `api_key=rust-secret-456`，索引含两条 | 一致 |
| `EnvVarStorage`：映射/默认 `{ID}_API_KEY`、空值回退 `.env`、save/delete 抛 `NotImplementedError` | `storage.rs:580-670` | `env_var_storage_mapping_and_default_pattern`、`env_var_storage_reads_dotenv_fallback`、`env_var_storage_lists_only_mapped_available_ids` 断言值/错误文本 | 一致 |
| `TemplateResolver`：`{{id.key}}` 正则、缺失凭据/键错误、`fail_on_missing` 保留原文、记录 usage | `template.rs:25-136` | `template.rs` 测试断言解析结果与错误类型；`usage_templates_and_validation` | 一致 |
| `format_error_message`：缺失/无效/Aden 未连接三段、`_label` 规则、结尾提示 | `validation.rs:110-170` | `formats_error_message_sections` 断言完整片段与结尾 | 一致 |

### 独立重算（V9）

```sh
uv run --no-project --with 'cryptography==43.*' python - <<'PY'
from cryptography.fernet import Fernet
print(Fernet(b"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=").decrypt(
  b"gAAAAABq_D7giOz2HXg32Gm5vMm3gaLNvM_iOrdHsDme0fe1NF3lnq-X4Ud6PEFa1iJsocMfE2JyvBiDmfX1WNmlutuXPEUD_QVgioLZOrxRrQsjG9O6XB0="))
PY
# → b'python-token-payload'；固定 IV 向量 → b'golden-payload'
```

## 缺陷与缺口

1. **REG-022（记录性，格式差异）**：Rust 写 `metadata/index.json` 时 `storage.rs:295-297` 追加 `\n`、`serde_json::to_vec_pretty` 输出原始 UTF-8、`IndexEnvelope.credentials` 用 `BTreeMap` 排序；Python `_write_index` 为 `json.dump(..., indent=2)`（无尾换行、`ensure_ascii=True`、插入序）。两端均可用 `json.load` 读回（已实测），索引又被文档定义为开发者可读派生物，故不判 FAIL；若未来把索引纳入冻结字节契约，需要修正。
2. 记录性说明：Rust 对目录/文件强制 0700/0600（Go 端口加固，Python 依 umask 0644）；更严格，不影响读取。
3. 已知范围缺口（非本 crate 缺陷）：`oauth2/`、`local/`、`aden/` 后端与 CLI（MAP DATA-10/11、CLI-07）未全部落在本 crate；`validation.rs:252` 明确 `verify` 健康检查留待运行时注入。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-credentials -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-credentials --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-credentials
```
