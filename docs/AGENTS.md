# lore for agents

lore gives a local LLM all of Wikipedia (and more), offline, with citations.
It speaks MCP in two ways:

- **stdio**: `lore mcp`. The client starts lore as a subprocess. This is the simplest setup for a single machine.
- **HTTP**: `lore serve` serves streamable-HTTP MCP at `/mcp`, beside the web reader and the JSON API. Use it when lore runs on another box.

Both open the database read-only. `GET /llms.txt` on a running server describes
the JSON API for agents that don't speak MCP.

## Tools

| tool | what it does | output bound |
|---|---|---|
| `search` | hybrid keyword + semantic search; `source` filter; `passages=true` returns the best passages with ids | ≤25 hits, ≤1000 chars each |
| `get_article` | article text tagged with passage ids (`[history.p2]`), plus url, license, QID and section outline; `level`, `section`, `offset` | default 4000, max 20,000 chars per call |
| `facts` | Wikidata properties for an article | default 40, max 200 properties; 8 values each |
| `related` | linked, semantically near and linking articles | ≤50 items, 40 outgoing links |
| `random` | a random article | default 1500 chars |
| `sources` | installed sources, counts, licenses | a few hundred bytes |

A typical chain looks like this:

1. `search("who discovered penicillin")` finds the slug.
2. `get_article(slug)` returns the outline and lead.
3. `get_article(slug, section="discovery")` returns just that section.
4. `facts(slug)` returns dates and places.

Cite the `url` and the passage id you quote.

## Claude Code

stdio, local data:

```bash
claude mcp add lore -- lore --db /path/to/lore.db mcp
```

HTTP, lore running elsewhere (the server must allow that host name; see
`LORE_MCP_ALLOWED_HOSTS` below, or remote clients get 403):

```bash
claude mcp add --transport http lore http://lore-host:3000/mcp
```

Or in `.mcp.json` at a project root:

```json
{
  "mcpServers": {
    "lore": { "command": "lore", "args": ["--db", "/path/to/lore.db", "mcp"] }
  }
}
```

## Claude Desktop

`~/Library/Application Support/Claude/claude_desktop_config.json` (macOS) or
`%APPDATA%\Claude\claude_desktop_config.json` (Windows):

```json
{
  "mcpServers": {
    "lore": {
      "command": "/usr/local/bin/lore",
      "args": ["--db", "/path/to/lore.db", "mcp"]
    }
  }
}
```

Use an absolute path to the binary, because Desktop doesn't use your shell's
`PATH`. To reach lore on another machine on your LAN, bridge it to stdio
(`mcp-remote` refuses plain `http://` to non-localhost hosts without
`--allow-http`):

```json
{
  "mcpServers": {
    "lore": { "command": "npx", "args": ["-y", "mcp-remote", "http://lore-host:3000/mcp", "--allow-http"] }
  }
}
```

## Any other MCP client

- stdio: command `lore`, args `["--db", "/path/to/lore.db", "mcp"]`.
- Streamable HTTP: URL `http://<host>:<port>/mcp`, no auth. Start the server with
  `LORE_MCP_ALLOWED_HOSTS=<host>` (or `<host>:<port>`) when clients reach it by a
  name other than localhost.

The server has no auth. Bind it to a trusted network or put it behind a proxy that adds auth.

Quick check with the MCP Inspector (not yet run against lore; flags per the
Inspector's docs):

```bash
npx @modelcontextprotocol/inspector --cli lore --db /path/to/lore.db mcp --method tools/list
```

```bash
npx @modelcontextprotocol/inspector --cli http://localhost:3000/mcp --transport http --method tools/call --tool-name search --tool-arg query=entropy
```

## Environment

| var | effect |
|---|---|
| `LORE_PUBLIC_URL` | base of the canonical article URLs in results. Set it to your own server: the default is the maintainer's instance, `https://wiki.pedersen.garden`. |
| `LORE_VEC_DIR`, `LORE_EMBED_URL`, `LORE_EMBED_KEY` | semantic search: the vector index and an OpenAI-compatible embeddings endpoint for queries. Without them, search is keyword-only. |
| `LORE_MCP_ALLOWED_HOSTS` | extra `Host` values `/mcp` accepts, comma-separated (`lore.lan,lore.lan:3000`); loopback and the `LORE_PUBLIC_URL` host are always allowed; `*` disables the check. Without it, remote clients get 403 (DNS-rebinding guard). |
| `RUST_LOG` | log level; `lore mcp` logs to stderr only |

## Citations in the JSON API

`/api/article/{slug}` returns `sections`, each with `passages`. Every passage
has an `id` and `start`/`end`: Unicode-character offsets into `body`, end
exclusive. `body[start:end]` in Python is exactly the passage. Offsets hold for
the article's `rev`. `/api/passages?q=` finds the best passages across the top
search hits. Retrieval is article-level (one embedding per article), and
passages are ranked lexically inside each article.
