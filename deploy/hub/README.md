# Host a Cito Hub

Run the official standalone Linux Hub image without cloning this repository.
[Host a Hub](https://cito.tefx.one/docs/hosting.html) is the full operator guide.

## Choose where the Hub runs

- **Client Mac:** In Cito, open **Settings → Hubs & Network → Add Hub…**. In
  **Invite or Hub URL**, choose **Paste** for a trusted invite from the clipboard,
  or enter the Hub base URL. Sign in
  or enter the shared token in Cito if the operator requires it. The Hub's public
  landing page is not a login or account page.
- **Shared Mac:** Sharing publishes the Mac's existing built-in Hub; it doesn't
  start a second database. Its Hub data is in the Mac daemon's effective state
  directory (normally `~/.cito`). Stopping sharing leaves the local Hub running.
- **Standalone host:** Run `cito hub` on the machine that will hold the data.
  With no overrides the database is `~/.cito/hub/hub.sqlite` for the service
  user. `--data-dir` overrides `CITO_HUB_DATA_DIR`. The default No Auth listener
  binds to loopback; Token and OIDC default to an all-interface bind, so set
  `--bind` explicitly when using a local reverse proxy.
- **Container host:** The image binds on `0.0.0.0:4291` inside the container.
  Publish it on host loopback only and let a TLS reverse proxy handle public access.

## Run the official Hub image

Use Docker with Linux kernel 5.3 or newer and `pidfd_open` available inside the
container. GHCR serves both `linux/amd64` and `linux/arm64`. These examples use
`:latest` for evaluation; pin a published `:vX.Y.Z` or its OCI index digest in
production. Choose **one** access mode below and write `hub.env` with mode
`0600`. Replace the example values; Docker administrators can inspect the
container environment. Omit unused optional settings rather than leaving them blank.

Token mode (`hub.env`):

```dotenv
CITO_HUB_NAME=work
CITO_AUTH_MODE=token
CITO_HUB_TOKEN=<strong-shared-token>
CITO_HUB_PUBLIC_URL=https://hub.example.com
```

OIDC mode (`hub.env`; configure the [provider and PKCE callback](https://cito.tefx.one/docs/hosting.html#oidc) first):

```dotenv
CITO_HUB_NAME=work
CITO_AUTH_MODE=oidc
CITO_OIDC_ISSUER=https://id.example.com
CITO_OIDC_CLIENT_ID=cito
CITO_OIDC_REDIRECT_PORT=8400
CITO_HUB_PUBLIC_URL=https://hub.example.com
```

Start either mode with the same command:

```sh
docker run -d --name cito-hub --restart unless-stopped \
  -p 127.0.0.1:4291:4291 --env-file hub.env \
  --mount type=volume,source=cito-hub-data,target=/data \
  ghcr.io/tefx/cito-hub:latest
docker exec cito-hub cito hub healthcheck
```

The Hub runs as UID/GID `10001:10001`. Bind mounts for writable `/data` must
have that ownership. For an upgrade, stop the old container, back up and
reuse its **actual** volume (often `hub_cito-hub-data` with the default
Compose project), and verify the new user can read and write the existing data.
Do not substitute a new volume or run two Hubs against the same database.
Bundled Telegram is under `/usr/local/share/cito/plugins/telegram`; mount
external plugin overrides at `/app/plugins` read-only where possible. Saved
Hub data and storage-local plugins remain under `/data`.

Point DNS at the proxy host and use this Caddyfile for automatic HTTPS:

```caddyfile
hub.example.com {
    reverse_proxy 127.0.0.1:4291 {
        flush_interval -1
    }
}
```

Keep the upstream in Token or OIDC mode. Set `CITO_HUB_PUBLIC_URL` to the
public **base** `https://hub.example.com`, not `https://hub.example.com/mcp`.
The Hub appends `/mcp` and advertises that URL in `/health`.

On an OIDC Hub, use `cito whoami --hub work` on a signed-in client to find the
exact verified `subject` (OIDC `sub`) for `CITO_OIDC_ADMIN_USERS`. It is not the
login, display name, or Cito principal ID. Recreate the container with the same
volume after changing the allowlist or other environment settings.

The optional [Compose template](docker-compose.yml) pulls the image (override
`CITO_HUB_IMAGE` with a published pin), uses the same `/data` layout and
loopback binding, and forwards the optional Hub, OIDC, Telegram, and push
settings when set. Copy [`.env.example`](.env.example) to `.env` in the Compose
project, set the selected access mode explicitly, and run `docker compose up -d`. For a local
source build instead, run `docker build -f deploy/hub/Dockerfile -t cito-hub:local .`
from the repository root, then substitute `cito-hub:local` in the run command.
That source image bundles Telegram in `/app/plugins`; the release image uses
that path for overrides. On one Mac, the built-in `local://` Hub needs neither
path. See [Share or Join a Hub](https://cito.tefx.one/docs/guide.html#lan-and-team-hubs)
for private Mac sharing and **Incoming Message Safety**.

Before exposing the service, follow the operator guide to configure
[authentication and TLS](https://cito.tefx.one/docs/hosting.html#reverse-proxy).
It also covers [Docker Compose configuration](https://cito.tefx.one/docs/hosting.html#docker),
[native systemd deployment](https://cito.tefx.one/docs/hosting.html#systemd),
[OIDC](https://cito.tefx.one/docs/hosting.html#oidc),
[remote MCP and RFC 9728 discovery](https://cito.tefx.one/docs/hosting.html#remote-mcp),
[MCP Events, Standard Webhooks, and push administration](https://cito.tefx.one/docs/hosting.html#event-push),
[Telegram service modes](https://cito.tefx.one/docs/hosting.html#telegram),
[backup and restore](https://cito.tefx.one/docs/hosting.html#backup), and the
[environment variable reference](https://cito.tefx.one/docs/hosting.html#environment).

For a Telegram bot shared across several Hubs, choose **Replies & Alerts (Primary)** on just one Hub and **Alerts Only (Shared Bot)** on the others before saving the same token. Pair on the Primary Hub; link or enter that Chat ID on the others and choose **Send Test**. Alerts Only does not poll Telegram or accept pairing commands or replies. To provision a secondary Hub at startup, set `CITO_TELEGRAM_INBOUND_MODE=outbound_only` with its token. Pass it through `hub.env` for `docker run` or the Compose environment; keep the same `/data` on recreation and retain any `/app/plugins` mount; see the [Telegram operator instructions](https://cito.tefx.one/docs/hosting.html#telegram).

For a [cloud chat connector](https://cito.tefx.one/docs/guide.html#cloud-chat),
set `CITO_HUB_PUBLIC_URL` (or `cito hub --public-url`) to the public HTTPS Hub base,
not the `/mcp` endpoint. Set the MCP and push keys you use in the environment
of the container, not just the invoking shell. Read the
advertised `mcp_url` from `/health` or use **Copy MCP URL** in Cito for the
connector. Connectors need the authentication and capabilities supported by
that Hub; the URL itself carries no credentials. Opening the service page or
connecting a chat does not by itself register a listener.

## Manage push registrations on the Hub host

Identify the running service, its effective access mode, and its mounted data
before operating. These commands act on a local database, not a remote URL.
The examples target `/data`. For a container, prefix the commands with
`docker exec cito-hub` (or `docker compose exec cito-hub` from the Compose
project). Use the actual native data directory instead of `/data` for native installs.

Inspect registrations without changing them:

```sh
cito hub push list --data-dir /data
```

Compare the returned `database` path with the running service's database. An
empty list describes only that database. A missing database reports an error,
not zero registrations. An unrelated or restored database at a valid path is
not evidence about the running service. The listing shows each subscription's
status and `consecutive_failures`: a successful delivery resets the count, and
the Hub deactivates the subscription after five consecutive terminal delivery
failures or immediately on HTTP `410`.

To add a registration, use a principal with an existing listener in the
intended session. Configure the same `CITO_PUSH_ALLOWED_HOSTS` on the service
and in the administration environment; it is a comma-separated list of exact
HTTPS destination hosts, empty by default. Inject `CITO_PUSH_SIGNING_SECRET`
privately into the add process (for Docker, pass `-e CITO_PUSH_SIGNING_SECRET`
to `docker exec` to forward the value from your environment), and set `--auth`
to match the running service.
For example, on a Token Hub:

```sh
cito hub push add --data-dir /data --auth token --principal '<principal-id>' \
  --session '<session-id>' --url 'https://receiver.example.com/events'
```

By default, `add` verifies the callback with a signed challenge. Use the bare
`--no-challenge` flag only for an HTTPS receiver you have verified separately.
It skips the verification POST, not the Hub's destination checks or delivery
credentials: `StandardMcpEvent` still needs the signing secret and `BearerJson`
needs its bearer token. See the [credential matrix and security checks](https://cito.tefx.one/docs/hosting.html#event-push).
Keep secrets out of command lines and shared logs. Hosted `events/subscribe`
verifies the callback by default; bypass requires explicit self-service host
opt-in. The hosted Events API requires a capability declaration on each Events request. A successful push is receipt by the
external service, not read or handled. Receivers of signed pushes should
deduplicate retries by `webhook-id`.

To remove one registration, check the database and copy its exact
`subscription_id` from `list`. Removal does not acknowledge signals:

```sh
cito hub push remove --data-dir /data --id '<subscription-id>'
```

## Back up and rehearse recovery

Take a consistent SQLite backup with SQLite's `.backup` operation against the
actual `hub.sqlite` (or stop the service and snapshot the whole data directory,
including any WAL sidecars). Do not copy just the live main file. Preserve any
required plugin files (including any host mount for `/app/plugins`) and service
configuration separately. Store the container database in its `/data` volume. Backups contain
private messages and credentials; restrict access to them.

Restore into a new directory or named volume, never over a running Hub. Before
starting a rehearsal instance, isolate it from production ingress and egress;
restored channel or push jobs may otherwise contact real destinations. Keep
production credentials and publication off the rehearsal instance. Inspect the
restored database with `push list` and verify local health and expected data
using an isolated bind and port. Only after verifying recovery, stop the
production service and switch it to the recovered storage in a planned handoff.
Keep the original volume for rollback and run only one active copy.
