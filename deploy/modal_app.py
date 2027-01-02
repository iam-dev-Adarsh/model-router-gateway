"""Modal deployment for model-router-gateway.

One container runs three mock backends on 127.0.0.1:9001, 9002 and 9003 plus
the gateway on 127.0.0.1:8081. nginx listens on 0.0.0.0:8080 and is the only
port Modal exposes over HTTPS:

  /v1/*, /healthz, /metrics, /admin*  -> gateway (127.0.0.1:8081)
  /mock-a/control, /mock-a/control/recover, /mock-a/health -> mock-a (9001)
  /mock-b/... -> mock-b (9002)
  /mock-c/... -> mock-c (9003)

Secrets come from Modal secrets:
  router-admin      ROUTER_ADMIN_PASSWORD
  router-api-keys   ROUTER_API_KEYS
No secret value is stored in this file or in the repo.
"""

import subprocess

import modal

APP_NAME = "model-router-gateway"
GATEWAY_PORT = 8080

image = (
    modal.Image.from_registry("rust:1-slim-bookworm", add_python="3.12")
    .apt_install("ca-certificates", "nginx-light", "curl")
    .workdir("/app")
    .add_local_file("Cargo.toml", "/app/Cargo.toml", copy=True)
    .add_local_file("Cargo.lock", "/app/Cargo.lock", copy=True)
    .add_local_dir("src", "/app/src", copy=True)
    .add_local_dir("static", "/app/static", copy=True)
    .add_local_file("deploy/modal_router.toml", "/app/config/router.toml", copy=True)
    .add_local_file("deploy/nginx.conf", "/etc/nginx/conf.d/default.conf", copy=True)
    .add_local_file("deploy/start.sh", "/app/start.sh", copy=True)
    .run_commands(
        "cargo build --release --bin gateway --bin mock-backend",
        "chmod +x /app/start.sh",
        "rm -rf /app/target/release/deps /app/target/release/build /app/target/release/incremental",
        "ls -la /app/target/release/gateway /app/target/release/mock-backend",
    )
)

app = modal.App(APP_NAME)


@app.function(
    image=image,
    secrets=[
        modal.Secret.from_name("router-admin"),
        modal.Secret.from_name("router-api-keys"),
    ],
    timeout=3600,
    scaledown_window=60,
    max_containers=1,
    min_containers=0,
)
@modal.web_server(port=GATEWAY_PORT, startup_timeout=120)
def gateway():
    # start.sh starts the three mocks, then nginx, then the gateway in the
    # foreground. Modal waits for port 8080 to answer before sending traffic.
    subprocess.Popen(["/bin/sh", "/app/start.sh"])
