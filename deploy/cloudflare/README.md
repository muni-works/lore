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
- **Deploys:** a deploy does not restart a running container, so the Durable
  Object replaces one that is on an older image at its next request. Cached
  pages are keyed by the deploy's version, and browsers keep a page for five
  minutes.
- **`/mcp` limits:** 60 requests a minute per address and 600 a minute in
  all, answered with 429 beyond that. Cloudflare counts these per location and
  approximately, so treat them as a brake, not a quota.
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
room: the image is 2.2 GB, which also fits `basic`'s 4 GB.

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

## Tested

Run locally with `wrangler dev` (wrangler 4.173, Docker): pages, search, the
atlas and `/mcp` answer through the Worker, and a repeat GET is an edge cache
hit. The same setup runs the public demo at <https://lore.muni.works>, where a
cold start takes about 9 seconds.

## Deploy

Needs Docker on an amd64 host, Node 22.19 or later, and a Cloudflare account on
the Workers Paid plan. Wrangler builds `Dockerfile` on the machine it runs on.

```sh
docker build -t lore:main ../..   # the base image, from the repo root
npm install
npx wrangler login                # or set CLOUDFLARE_API_TOKEN
npx wrangler deploy
```

Before deploying, edit `wrangler.jsonc`:

- `PUBLIC_URL`: the address the demo will have.
- `build_vars.BASE`: the lore image to add the pack to.
- `build_vars.PACKS_URL`: where to pull the pack from. Empty uses lore's
  default pack host, which must be published first.
