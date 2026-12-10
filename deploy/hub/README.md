# Host a Cito Hub

This directory contains the [Dockerfile](Dockerfile) and
[Docker Compose file](docker-compose.yml) for the standalone Linux Hub.
[Host a Hub](https://tefx.github.io/cito/docs/hosting.html) is the full operator guide.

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

Before exposing the service, follow the operator guide to configure
[authentication and TLS](https://tefx.github.io/cito/docs/hosting.html#reverse-proxy).
It also covers [Docker Compose configuration](https://tefx.github.io/cito/docs/hosting.html#docker),
[native systemd deployment](https://tefx.github.io/cito/docs/hosting.html#systemd),
[OIDC](https://tefx.github.io/cito/docs/hosting.html#oidc),
[remote MCP and RFC 9728 discovery](https://tefx.github.io/cito/docs/hosting.html#remote-mcp),
[MCP Events, Standard Webhooks, and push administration](https://tefx.github.io/cito/docs/hosting.html#event-push),
[Telegram service modes](https://tefx.github.io/cito/docs/hosting.html#telegram),
[backup and restore](https://tefx.github.io/cito/docs/hosting.html#backup), and the
[environment variable reference](https://tefx.github.io/cito/docs/hosting.html#environment).

For a [cloud chat connector](https://tefx.github.io/cito/docs/guide.html#cloud-chat),
set `CITO_HUB_PUBLIC_URL` (or `cito hub --public-url`) to the public HTTPS Hub base,
not the `/mcp` endpoint. Add the required MCP and push environment keys to the
Compose service explicitly; the bundled file does not forward them.
