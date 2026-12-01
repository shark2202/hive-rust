#!/usr/bin/env python3
"""MIG-03/09: local credential store round-trip across Python and Rust.

1. Rust server `POST /api/credentials/local` writes an account.
2. Python decrypts it with the shared `secrets/credential_key`.
3. Python registry writes another account.
4. Rust `hive-cred inspect` reads it back.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

UPSTREAM = Path("/Users/mac/hive")
ROOT = Path(__file__).resolve().parent.parent
RUST_BIN = ROOT / "rust" / "target" / "debug" / "hive"


def wait_health(port: int) -> None:
    for _ in range(60):
        result = subprocess.run(
            ["curl", "-s", "-m", "1", "-o", "/dev/null", "-w", "%{http_code}",
             f"http://127.0.0.1:{port}/api/health"],
            capture_output=True, text=True,
        )
        if result.stdout == "200":
            return
        time.sleep(0.5)
    raise SystemExit("rust server did not become healthy")


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="mig-cred-") as temp:
        home = Path(temp) / ".hive"
        home.mkdir(parents=True)
        env = dict(os.environ, HIVE_HOME=str(home))
        server = subprocess.Popen(
            [str(RUST_BIN), "serve", "--port", "18881"],
            env=env, cwd=UPSTREAM,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            wait_health(18881)
            subprocess.run(
                ["curl", "-s", "-m", "10", "-X", "POST",
                 "http://127.0.0.1:18881/api/credentials/local",
                 "-H", "content-type: application/json",
                 "-d", json.dumps({
                     "credential_id": "slack",
                     "account": "work",
                     "keys": {"SLACK_BOT_TOKEN": "xoxb-rust"},
                 })],
                check=True, capture_output=True, text=True,
            )
        finally:
            server.terminate()
            server.wait(timeout=10)

        key = (home / "secrets" / "credential_key").read_text().strip()

        # 2. Python decrypts the Rust-written credential.
        code = """
import sys
sys.path.insert(0, 'core')
from framework.credentials.storage import EncryptedFileStorage
storage = EncryptedFileStorage(base_path=sys.argv[1], encryption_key=sys.argv[2].encode())
credential = storage.load('slack/work')
assert credential.keys['SLACK_BOT_TOKEN'].get_secret_value() == 'xoxb-rust'
info = storage.load('slack/work')
print('python decrypt ok:', credential.id)
"""
        subprocess.run(
            ["uv", "run", "--project", str(UPSTREAM), "python", "-c", code,
             str(home / "credentials"), key],
            cwd=UPSTREAM, check=True,
        )

        # 3. Python writes another account through the local registry.
        code = """
import sys
sys.path.insert(0, 'core')
from framework.credentials.local.registry import LocalCredentialRegistry
registry = LocalCredentialRegistry.at_path(sys.argv[1])
info, _ = registry.save_account('hubspot', 'team', 'py-key', run_health_check=False,
                                extra_keys={'HUBSPOT_API_KEY': 'py-extra'})
print('python wrote:', info.credential_id, info.alias)
"""
        py_env = dict(env, HIVE_CREDENTIAL_KEY=key, HIVE_HOME=str(home))
        subprocess.run(
            ["uv", "run", "--project", str(UPSTREAM), "python", "-c", code,
             str(home / "credentials")],
            cwd=UPSTREAM, env=py_env, check=True,
        )

        # 4. Rust reads both accounts.
        inspect = subprocess.run(
            [str(RUST_BIN.parent / "hive-cred"), "inspect", "hubspot", "--json"],
            env=env, capture_output=True, text=True, check=True,
        )
        value = json.loads(inspect.stdout)
        assert value["accounts"], value
        assert value["accounts"][0]["alias"] == "team", value
        slack = subprocess.run(
            [str(RUST_BIN.parent / "hive-cred"), "browse", "--json"],
            env=env, capture_output=True, text=True, check=True,
        )
        connected = json.loads(slack.stdout)["connected"]
        providers = {account["provider"] for account in connected}
        assert {"slack", "hubspot"} <= providers, connected
    print("mig-credential-roundtrip: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
