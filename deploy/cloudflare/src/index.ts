// lore public demo: one lore container behind a Worker.
//
// The pack is read-only, so every successful GET is the same for everyone and
// is cached at the edge. The container only wakes for cache misses and /mcp,
// and sleeps when idle. All traffic goes to a fixed pool of instances, which
// caps what a traffic spike can cost.
import { DurableObject } from "cloudflare:workers";

interface Env {
	LORE: DurableObjectNamespace<LoreDemo>;
	PUBLIC_URL: string;
	// Changes on every deploy. Used to replace a container left over from an
	// older deploy and to keep one deploy's cached pages away from the next.
	VERSION: WorkerVersionMetadata;
	// Limits on /mcp, which is the one path that always reaches the container.
	MCP_PER_CALLER: RateLimit;
	MCP_ALL: RateLimit;
}

const PORT = 8080;
// Instance size; see the README for the measurements behind it.
const INSTANCE = "basic" as const;
const INACTIVITY_TIMEOUT_MS = 10 * 60 * 1000;
// Number of container instances traffic is spread over. This is the ceiling.
const POOL_SIZE = 1;
const CACHE_TTL_S = 24 * 60 * 60;
// How long a browser may keep a page. Short, so a deploy shows up soon; the
// edge copy above is keyed per deploy and can live longer.
const BROWSER_TTL_S = 5 * 60;

// The edge copy of a page says a day; browsers get the short lifetime.
function forBrowser(response: Response): Response {
	if (!response.headers.get("content-type")?.startsWith("text/html")) return response;
	const out = new Response(response.body, response);
	out.headers.set("cache-control", `public, max-age=${BROWSER_TTL_S}`);
	return out;
}
// Answers that differ per request.
// Set by the Durable Object: the deploy whose container produced a response.
// After a deploy the object can run the old code, and so the old container,
// for a few minutes; those answers must not be cached as the new deploy's.
const BUILD_HEADER = "x-lore-build";
const UNCACHED = [/^\/random/, /^\/api\/random/, /^\/healthz/, /^\/mcp/];

export class LoreDemo extends DurableObject<Env> {
	private starting: Promise<void> | undefined;
	private monitoring: Promise<void> | undefined;
	private imageChecked = false;
	// The deploy that started the running container.
	private build = "";

	constructor(ctx: DurableObjectState, env: Env) {
		super(ctx, env);
		const container = ctx.container;
		if (container?.running) {
			void ctx.blockConcurrencyWhile(() =>
				container.setInactivityTimeout(INACTIVITY_TIMEOUT_MS),
			);
			this.observeExit();
		}
	}

	async fetch(request: Request): Promise<Response> {
		this.starting ??= this.startAndWaitForPort().finally(() => {
			this.starting = undefined;
		});
		await this.starting;

		const url = new URL(request.url);
		url.protocol = "http:";
		url.host = "container";
		const forwarded = new Request(url, request);
		forwarded.headers.delete("host");
		const response = await this.ctx.container!.getTcpPort(PORT).fetch(forwarded);
		// Say which deploy's container answered, so the Worker caches only its own.
		const out = new Response(response.body, response);
		out.headers.set(BUILD_HEADER, this.build);
		return out;
	}

	private async startAndWaitForPort(): Promise<void> {
		const container = this.ctx.container!;
		// A deploy does not restart a running container: it keeps its startup
		// image until it goes idle. Once per object lifetime, replace a container
		// that an earlier deploy started. (Comparing inspect().image with
		// images.base did not catch this in practice.)
		if (!this.imageChecked) {
			const started = await this.ctx.storage.get<string>("version");
			if (container.running && started !== this.env.VERSION.id) {
				console.log(`replacing container from ${started ?? "an older deploy"}`);
				await container.destroy();
			}
			this.build = started ?? "";
			this.imageChecked = true;
		}
		if (!container.running) {
			await this.ctx.storage.put("version", this.env.VERSION.id);
			this.build = this.env.VERSION.id;
			container.start({
				image: container.images.base,
				instance: INSTANCE,
				enableInternet: false,
				env: {
					LORE_PUBLIC_URL: this.env.PUBLIC_URL,
					// Requests reach lore with Host "container"; /mcp checks it.
					LORE_MCP_ALLOWED_HOSTS: "container",
				},
			});
		}
		this.observeExit();
		await container.setInactivityTimeout(INACTIVITY_TIMEOUT_MS);

		const port = container.getTcpPort(PORT);
		for (let attempt = 0; attempt < 300; attempt++) {
			try {
				const response = await port.fetch("http://container/healthz", {
					signal: AbortSignal.timeout(1000),
				});
				await response.body?.cancel();
				if (response.ok) return;
			} catch {
				// Not listening yet.
			}
			await scheduler.wait(200);
		}
		throw new Error("lore did not become ready on port 8080");
	}

	private observeExit(): void {
		if (this.monitoring) return;
		this.monitoring = this.ctx
			.container!.monitor()
			.then(() => console.log("lore container exited"))
			.catch((error: unknown) => console.error("lore container failed:", error))
			.finally(() => {
				this.monitoring = undefined;
			});
		this.ctx.waitUntil(this.monitoring);
	}
}

export default {
	async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
		const url = new URL(request.url);
		const cacheable =
			request.method === "GET" && !UNCACHED.some((re) => re.test(url.pathname));

		// The cache key carries the deploy's version, so a new deploy never
		// serves pages rendered by the old one.
		url.searchParams.set("__v", env.VERSION.id);
		const cacheKey = new Request(url, { method: "GET" });
		if (cacheable) {
			const hit = await caches.default.match(cacheKey);
			if (hit) return forBrowser(hit);
		}

		// /mcp is open to anyone and never cached. Callers have no identity but
		// their address, so that is the per-caller key; the second limit caps
		// what all of them together can ask of the one container.
		if (url.pathname.startsWith("/mcp")) {
			const caller = request.headers.get("cf-connecting-ip") ?? "unknown";
			const [own, all] = await Promise.all([
				env.MCP_PER_CALLER.limit({ key: caller }),
				env.MCP_ALL.limit({ key: "all" }),
			]);
			if (!own.success || !all.success) {
				return new Response("Too many requests to the demo's MCP endpoint. Run your own: https://github.com/muni-works/lore", {
					status: 429,
					headers: { "retry-after": "60" },
				});
			}
		}

		const name = `pool-${Math.floor(Math.random() * POOL_SIZE)}`;
		let response: Response;
		try {
			response = await env.LORE.getByName(name).fetch(request);
		} catch (error) {
			console.error("container request failed:", error);
			return new Response("The demo is waking up. Try again in a few seconds.", {
				status: 503,
				headers: { "retry-after": "10" },
			});
		}

		const current = response.headers.get(BUILD_HEADER) === env.VERSION.id;
		if (cacheable && current && response.status === 200) {
			const copy = new Response(response.body, response);
			copy.headers.set("cache-control", `public, max-age=${CACHE_TTL_S}`);
			ctx.waitUntil(caches.default.put(cacheKey, copy.clone()));
			return forBrowser(copy);
		}
		return response;
	},
} satisfies ExportedHandler<Env>;
