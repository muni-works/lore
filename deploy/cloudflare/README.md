# lore demo on Cloudflare

One lore container behind a Worker, serving a single pack. Nothing here touches
a homelab.

## How it works

- **Image:** `Dockerfile` takes the lore image and runs `lore pull` at build
  time, so the pack is inside the image. Cloudflare wipes container disk on
  every sleep, so pulling at start would mean a full download on every wake.
- **Worker:** `src/index.ts` forwards requests to the container and caches
  every successful GET at the edge for a day. The pack is read-only, so a page
  is the same for everyone. `/random`, `/healthz` and `/mcp` are not cached.
- **Cost ceiling:** traffic goes to a fixed pool of instances (`POOL_SIZE`,
  1 by default), and an idle instance sleeps after 10 minutes.

## Sizing

Measured with the `wikipedia-simple` pack (222k articles, 1.4 GB installed)
under Docker limits matching each instance type:

| instance | limits | ready | search | memory peak |
|---|---|---|---|---|
| basic | 1 GiB, 1/4 vCPU | 0.25 s | 40–70 ms | 32 MB |
| standard-1 | 4 GiB, 1/2 vCPU | under 0.1 s | 20–30 ms | 31 MB |

`basic` is the default. `lite` has enough memory, but its 2 GB disk leaves no
room: the image is 1.6 GB.

These times are for the process once the image is on the host. Cloudflare's
own image fetch on a cold start comes on top and is not measured here.

A `basic` instance that never sleeps costs about $7 a month in memory and disk
at the published rates, on top of the $5 Workers Paid plan.

## Not included

- **Semantic search.** The pack has vectors, but lore needs an embeddings
  server for queries (`LORE_EMBED_URL`). The demo runs keyword-only. Workers AI
  serves the same model (`@cf/qwen/qwen3-embedding-0.6b`); wiring it in needs a
  check that its vectors match the pack's.
- **`/mcp` is open** to anyone who can reach the demo.

## Deploy

Needs Docker, Node 22.19 or later, and a Cloudflare account on the Workers
Paid plan.

```sh
docker build -t lore:main ../..          # or use a published lore image
npm install
npx wrangler login
# set PUBLIC_URL in wrangler.jsonc to the address the demo will have
npx wrangler deploy
```

Wrangler builds `Dockerfile` itself. Pass the base image and pack host with
build args if the defaults (`ghcr.io/muni-works/lore:latest`, lore's default
pack host) are not published yet.
