# Host a Cito Hub

This directory contains the [Dockerfile](Dockerfile) and
[Docker Compose file](docker-compose.yml) for the standalone Linux Hub.
[Host a Hub](https://tefx.github.io/cito/docs/hosting.html) is the full operator
and environment variable reference.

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
[Telegram service modes](https://tefx.github.io/cito/docs/hosting.html#telegram),
[backup and restore](https://tefx.github.io/cito/docs/hosting.html#backup), and the
[environment variable reference](https://tefx.github.io/cito/docs/hosting.html#environment).
