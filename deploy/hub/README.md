# Host a Cito Hub

This directory contains the [Dockerfile](Dockerfile) and
[Docker Compose file](docker-compose.yml) for the standalone Linux Hub.
[Host a Hub](https://cito.tefx.one/docs/hosting.html) is the full operator guide.

## Choose where the Hub runs

- **Client Mac:** Use Cito Settings → Hubs & Network to connect. Use **Join from
  Clipboard** for a trusted invite or **Add Hub** for the Hub base URL. Sign in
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
- **Container host:** Compose binds inside the container on `0.0.0.0:4291`,
  publishes to the host on `127.0.0.1:4291`, and mounts the named volume at
  `/data`. Neither the client Mac nor the host user's `~/.cito/hub` is that volume.

## Try the Hub locally

Use Docker Compose on a host with Linux kernel 5.3 or newer and `pidfd_open`
available to the container. From the repository root, run:

```sh
docker compose -f deploy/hub/docker-compose.yml up -d --build
docker compose -f deploy/hub/docker-compose.yml logs --tail=50 cito-hub
curl --fail http://127.0.0.1:4291/health
```

The default is unauthenticated and published on host loopback only. The health
check should return `"ok": true`. Do not expose this unauthenticated Hub through
a public proxy.

The Compose volume persists across container restarts. To stop the Hub without
removing its data, run:

```sh
docker compose -f deploy/hub/docker-compose.yml stop
```

## Deploy a shared Hub

On one Mac, use the built-in `local://` Hub. To share that same Hub privately, open **Settings → Hubs & Network → Share This Mac as a Hub**. Choose **Tailscale** or **Local IP** when offered. Expand **Sharing Options** to set Access and **Prompt Guard**, which defaults to **Protected (Fenced)** for incoming HTTP signals; **Trusted (Unfenced)** is a separate choice, not an access mode. See [Share or Join a Hub](https://cito.tefx.one/docs/guide.html#lan-and-team-hubs).

Use a standalone Token or OIDC Hub for an independently hosted service. On OIDC Hubs, `CITO_OIDC_ADMIN_USERS` matches the verified OIDC `sub` claim exactly, not the user's display name or login. Restart the service after changing that allowlist; recreate the container if its environment changed.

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

For a Telegram bot shared across several Hubs, choose **Replies & Alerts (Primary)** on just one Hub and **Alerts Only (Shared Bot)** on the others before saving the same token. Pair on the Primary Hub; link or enter that Chat ID on the others and choose **Send Test**. Alerts Only does not poll Telegram or accept pairing commands or replies. To provision a secondary Hub at startup, set `CITO_TELEGRAM_INBOUND_MODE=outbound_only` with its token. For Compose, add this mode variable explicitly to the service environment; see the [Telegram operator instructions](https://cito.tefx.one/docs/hosting.html#telegram).

For a [cloud chat connector](https://cito.tefx.one/docs/guide.html#cloud-chat),
set `CITO_HUB_PUBLIC_URL` (or `cito hub --public-url`) to the public HTTPS Hub base,
not the `/mcp` endpoint. Add the required MCP and push environment keys to the
Compose service explicitly; the bundled file does not forward them. Read the
advertised `mcp_url` from `/health` or use **Copy MCP URL** in Cito for the
connector. Connectors need the authentication and capabilities supported by
that Hub; the URL itself carries no credentials. Opening the service page or
connecting a chat does not by itself register a listener.

## Manage push registrations on the Hub host

Identify the running service, its effective access mode, and its mounted data
before operating. These commands act on a local database, not a remote URL.
For Compose, run `docker compose -f deploy/hub/docker-compose.yml exec cito-hub`
followed by the appropriate `cito hub push` command, using `--data-dir /data`.
Use the actual native data directory instead of `/data` for native installs.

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
privately into the add process, and set `--auth` to match the running service.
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
always verifies the callback, and the hosted Events API requires a capability
declaration on each Events request. A successful push is receipt by the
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
required plugin files and service configuration separately. Backups contain
private messages and credentials; restrict access to them.

Restore into a new directory or named volume, never over a running Hub. Before
starting a rehearsal instance, isolate it from production ingress and egress;
restored channel or push jobs may otherwise contact real destinations. Keep
production credentials and publication off the rehearsal instance. Inspect the
restored database with `push list` and verify local health and expected data
using an isolated bind and port. Only after verifying recovery, stop the
production service and switch it to the recovered storage in a planned handoff.
Keep the original volume for rollback and run only one active copy.
