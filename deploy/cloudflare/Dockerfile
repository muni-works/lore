# lore demo image for Cloudflare Containers: the engine plus one pack, baked in.
# Container disk there is wiped on every sleep, so the pack cannot be pulled at
# start; it is installed at build time instead.
#   docker build -t lore-demo --build-arg BASE=lore:main deploy/cloudflare
ARG BASE=ghcr.io/muni-works/lore:latest
FROM ${BASE}
ARG PACK=wikipedia-simple
# Empty means lore's default pack host.
ARG PACKS_URL=
# /data is a VOLUME in the base image, and build-time writes to a volume are
# dropped, so the demo keeps its data elsewhere.
ENV LORE_DATA_DIR=/srv/lore
RUN mkdir -p /srv/lore \
 && if [ -n "$PACKS_URL" ]; then lore pull "$PACK" --from "$PACKS_URL"; else lore pull "$PACK"; fi \
 && rm -rf /srv/lore/jobs
WORKDIR /srv/lore
