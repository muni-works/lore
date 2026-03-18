#!/usr/bin/env bash
#
# synthesize.sh — Batch synthesis via claude -p (Claude Code Max)
#
# Pulls articles from lore DB, synthesizes compressed/dreamed/leveled
# versions using the Claude Code CLI, and writes results back.
#
# Usage:
#   ./scripts/synthesize.sh [mode] [options]
#
# Modes:
#   compressed  — Distill raw articles to core knowledge
#   dreamed     — Cross-domain synthesis from embedding pairs
#   leveled     — Rewrite at intro/intermediate/expert levels
#
# Options:
#   --model MODEL      Model to use (default: haiku)
#   --limit N          Max source articles to process (default: 1000)
#   --workers N        Parallel workers (default: 3)
#   --batch N          Articles per CLI call (default: 10)
#   --delay SECS       Delay between rounds (default: 2)
#   --dry-run          Show what would be done without calling claude
#   --db PATH          Database path (default: data/lore.db)
#
# Rate limit safety:
#   - 3 parallel workers (conservative)
#   - 2s delay between rounds
#   - Exponential backoff on errors
#   - Progress saved after each batch (resumable)

set -euo pipefail

# ── Defaults ──────────────────────────────────────────────────────────
MODE="${1:-compressed}"
shift 2>/dev/null || true

MODEL="haiku"
LIMIT=1000
WORKERS=3
BATCH_SIZE=10
DELAY=2
DRY_RUN=false
DB="data/lore.db"
LORE="./target/release/lore"

# ── Parse options ─────────────────────────────────────────────────────
while [[ $# -gt 0 ]]; do
    case "$1" in
        --model)   MODEL="$2"; shift 2 ;;
        --limit)   LIMIT="$2"; shift 2 ;;
        --workers) WORKERS="$2"; shift 2 ;;
        --batch)   BATCH_SIZE="$2"; shift 2 ;;
        --delay)   DELAY="$2"; shift 2 ;;
        --dry-run) DRY_RUN=true; shift ;;
        --db)      DB="$2"; shift 2 ;;
        *)         echo "Unknown option: $1"; exit 1 ;;
    esac
done

# ── Directories ───────────────────────────────────────────────────────
WORK_DIR="data/synth"
mkdir -p "$WORK_DIR/queue" "$WORK_DIR/done" "$WORK_DIR/output"

CONSTITUTION="$(cat constitution.md)"
LOGFILE="$WORK_DIR/synth-${MODE}-$(date +%Y%m%d-%H%M%S).log"

log() { echo "[$(date +%H:%M:%S)] $*" | tee -a "$LOGFILE"; }

# ── System prompts ────────────────────────────────────────────────────
SYSTEM_COMPRESSED="You are a knowledge synthesis engine. Follow these rules:

${CONSTITUTION}

Your task: distill articles to their core knowledge. For each article between ===ARTICLE_START slug=<slug>=== and ===ARTICLE_END===, output a distilled version between ===OUTPUT_START slug=<slug>=== and ===OUTPUT_END===. Extract key insights, principles, and facts. Write as a dense, clear textbook paragraph. Remove methodology details, citations, and boilerplate. Keep equations and worked examples. Output ONLY the distilled paragraphs with their delimiters."

SYSTEM_LEVELED_INTRO="You are a knowledge synthesis engine. Follow these rules:

${CONSTITUTION}

Your task: rewrite articles for a curious high school student. Use analogies and everyday language. For each article between ===ARTICLE_START slug=<slug>=== and ===ARTICLE_END===, output a rewritten version between ===OUTPUT_START slug=<slug>=== and ===OUTPUT_END===. Output ONLY the rewritten paragraphs with their delimiters."

SYSTEM_LEVELED_INTERMEDIATE="You are a knowledge synthesis engine. Follow these rules:

${CONSTITUTION}

Your task: rewrite articles at undergraduate level. Include key equations with intuition. For each article between ===ARTICLE_START slug=<slug>=== and ===ARTICLE_END===, output a rewritten version between ===OUTPUT_START slug=<slug>=== and ===OUTPUT_END===. Output ONLY the rewritten paragraphs with their delimiters."

SYSTEM_LEVELED_EXPERT="You are a knowledge synthesis engine. Follow these rules:

${CONSTITUTION}

Your task: rewrite articles with full rigor. Assume graduate-level domain knowledge. Include derivations. For each article between ===ARTICLE_START slug=<slug>=== and ===ARTICLE_END===, output a rewritten version between ===OUTPUT_START slug=<slug>=== and ===OUTPUT_END===. Output ONLY the rewritten paragraphs with their delimiters."

# ── Helper: export articles from DB ──────────────────────────────────
export_queue() {
    local mode="$1" limit="$2"

    # Use lore CLI to dump candidate articles as JSONL
    # We need a small helper for this — use the DB directly
    python3 << 'PYEOF' - "$DB" "$mode" "$limit" "$WORK_DIR/queue"
import sqlite3, sys, json, os

db_path, mode, limit, queue_dir = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
conn = sqlite3.connect(db_path)
# Ensure composite index for fast quality-ordered queries
conn.execute("CREATE INDEX IF NOT EXISTS idx_articles_stage_quality ON articles(stage, quality DESC)")

if mode == "compressed":
    suffix = "compressed"
elif mode in ("leveled-intro", "leveled-intermediate", "leveled-expert"):
    suffix = mode.split("-", 1)[1]
else:
    suffix = None

if suffix:
    min_q = 0.3 if mode == "compressed" else 0.5
    stage_filter = "('raw')" if mode == "compressed" else "('raw','compressed')"

    # First, get the set of already-synthesized parent slugs (fast index scan)
    done_slugs = set()
    for row in conn.execute(
        f"SELECT slug FROM articles WHERE slug LIKE '%-{suffix}'"
    ):
        done_slugs.add(row[0].replace(f"-{suffix}", ""))

    # Fetch top candidates by quality, skipping already-done ones
    # Prioritize STEM-tagged articles (domains not empty), then backfill
    # Over-fetch to account for filtering
    fetch_limit = min(limit * 2, limit + len(done_slugs) + 1000)
    candidates = conn.execute(f"""
        SELECT rowid, slug, title, body, domains
        FROM articles
        WHERE stage IN {stage_filter}
          AND quality > ?
        ORDER BY
          CASE WHEN domains IS NOT NULL AND domains != '' AND domains != '[]' THEN 0 ELSE 1 END,
          quality DESC
        LIMIT ?
    """, (min_q, fetch_limit)).fetchall()

    rows = []
    for c in candidates:
        if c[1] not in done_slugs:
            rows.append(c)
            if len(rows) >= limit:
                break
elif mode == "dreamed":
    # Cross-domain pairs from embeddings — handled separately
    rows = []
else:
    rows = []

count = 0
for row in rows:
    slug = row[1]
    title = row[2]
    body = row[3] or ""
    domains = row[4] or ""
    if len(body) < 200 or len(body) > 50000:
        continue
    path = os.path.join(queue_dir, f"{slug}.json")
    done_path = os.path.join(queue_dir.replace("queue", "done"), f"{slug}.json")
    if os.path.exists(done_path):
        continue  # already processed
    with open(path, "w") as f:
        json.dump({
            "slug": slug,
            "title": title,
            "body": body,
            "domains": domains,
        }, f)
    count += 1
    if count >= limit:
        break

print(count)
conn.close()
PYEOF
}

# ── Helper: build batch prompt from queue files ──────────────────────
build_batch() {
    local batch_files=("$@")
    local prompt=""

    for f in "${batch_files[@]}"; do
        slug=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['slug'])" "$f")
        # Truncate body to first 4000 chars to stay within context
        body=$(python3 -c "
import json, sys
d = json.load(open(sys.argv[1]))
b = d['body'][:4000]
print(b)
" "$f")
        prompt+="===ARTICLE_START slug=${slug}===
${body}
===ARTICLE_END===

"
    done

    echo "$prompt"
}

# ── Helper: parse batch output and write to DB ───────────────────────
parse_and_store() {
    local output="$1" mode="$2"

    python3 << 'PYEOF' - "$output" "$mode" "$DB" "$WORK_DIR"
import re, sys, sqlite3, json, os
from datetime import datetime

output_text = open(sys.argv[1]).read()
mode = sys.argv[2]
db_path = sys.argv[3]
work_dir = sys.argv[4]

# Parse ===OUTPUT_START slug=xxx=== ... ===OUTPUT_END===
pattern = r'===OUTPUT_START slug=([^=]+)===\s*(.*?)\s*===OUTPUT_END==='
matches = re.findall(pattern, output_text, re.DOTALL)

if not matches:
    print(f"WARNING: no outputs parsed from response", file=sys.stderr)
    sys.exit(0)

conn = sqlite3.connect(db_path)
stored = 0

for slug, body in matches:
    slug = slug.strip()
    body = body.strip()

    if not body or len(body) < 50:
        continue

    # Determine output slug and stage
    if mode == "compressed":
        out_slug = f"{slug}-compressed"
        stage = "compressed"
        title_suffix = "(compressed)"
    elif mode == "leveled-intro":
        out_slug = f"{slug}-intro"
        stage = "leveled"
        title_suffix = "(intro)"
    elif mode == "leveled-intermediate":
        out_slug = f"{slug}-intermediate"
        stage = "leveled"
        title_suffix = "(intermediate)"
    elif mode == "leveled-expert":
        out_slug = f"{slug}-expert"
        stage = "leveled"
        title_suffix = "(expert)"
    else:
        continue

    # Get original article info
    row = conn.execute(
        "SELECT title, source, domains FROM articles WHERE slug = ?",
        (slug,)
    ).fetchone()

    if not row:
        print(f"WARNING: source article {slug} not found", file=sys.stderr)
        continue

    orig_title, source, domains = row

    # Check if already exists
    exists = conn.execute(
        "SELECT 1 FROM articles WHERE slug = ?", (out_slug,)
    ).fetchone()
    if exists:
        continue

    # Insert
    conn.execute("""
        INSERT INTO articles (slug, title, body, stage, source, parent_slug, domains, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
    """, (
        out_slug,
        f"{orig_title} {title_suffix}",
        body,
        stage,
        source,
        slug,
        domains,
        datetime.utcnow().isoformat(),
    ))
    stored += 1

    # Mark as done
    done_path = os.path.join(work_dir, "done", f"{slug}.json")
    with open(done_path, "w") as f:
        json.dump({"slug": slug, "mode": mode, "out_slug": out_slug}, f)

conn.commit()
conn.close()
print(stored)
PYEOF
}

# ── Helper: run one worker ───────────────────────────────────────────
run_worker() {
    local worker_id="$1" system_prompt="$2" mode="$3"
    shift 3
    local batch_files=("$@")

    if [[ ${#batch_files[@]} -eq 0 ]]; then
        return
    fi

    local prompt
    prompt=$(build_batch "${batch_files[@]}")

    if $DRY_RUN; then
        log "  [W${worker_id}] DRY RUN: would process ${#batch_files[@]} articles"
        return
    fi

    local outfile="$WORK_DIR/output/batch-${worker_id}-$$.txt"
    local retries=0
    local max_retries=3

    while [[ $retries -lt $max_retries ]]; do
        # Pipe prompt via stdin (too large for shell argument)
        if echo "$prompt" | claude -p --model "$MODEL" \
            --system-prompt "$system_prompt" \
            --output-format text \
            --disallowedTools "Bash,Edit,Write,Read,Glob,Grep,Agent" \
            > "$outfile" 2>/dev/null; then

            # Parse and store results
            local stored
            stored=$(parse_and_store "$outfile" "$mode")
            log "  [W${worker_id}] stored $stored/${#batch_files[@]} articles"
            return
        else
            retries=$((retries + 1))
            local backoff=$((5 * retries * retries))
            log "  [W${worker_id}] error (attempt $retries/$max_retries), backing off ${backoff}s..."
            sleep "$backoff"
        fi
    done

    log "  [W${worker_id}] FAILED after $max_retries retries"
}

# ── Main synthesis loop ──────────────────────────────────────────────
run_synthesis() {
    local mode="$1" system_prompt="$2"

    log "Exporting up to $LIMIT articles for $mode synthesis..."
    local queue_count
    queue_count=$(export_queue "$mode" "$LIMIT")
    log "Queued $queue_count articles for $mode synthesis"

    if [[ "$queue_count" -eq 0 ]]; then
        log "Nothing to synthesize for $mode"
        return
    fi

    local total_processed=0
    local round=0

    while true; do
        # Grab next batch of files from queue
        local queue_files
        mapfile -t queue_files < <(ls "$WORK_DIR/queue/"*.json 2>/dev/null | head -$((WORKERS * BATCH_SIZE)))

        if [[ ${#queue_files[@]} -eq 0 ]]; then
            break
        fi

        round=$((round + 1))
        log "Round $round: processing ${#queue_files[@]} articles ($total_processed done so far)..."

        # Split into worker batches
        local pids=()
        for w in $(seq 0 $((WORKERS - 1))); do
            local start=$((w * BATCH_SIZE))
            local worker_files=("${queue_files[@]:$start:$BATCH_SIZE}")

            if [[ ${#worker_files[@]} -gt 0 ]]; then
                run_worker "$w" "$system_prompt" "$mode" "${worker_files[@]}" &
                pids+=($!)
            fi
        done

        # Wait for all workers
        for pid in "${pids[@]}"; do
            wait "$pid" 2>/dev/null || true
        done

        # Move processed queue files to done (those that got output)
        for f in "${queue_files[@]}"; do
            local slug
            slug=$(basename "$f" .json)
            if [[ -f "$WORK_DIR/done/${slug}.json" ]]; then
                rm -f "$f"
                total_processed=$((total_processed + 1))
            fi
        done

        # Remove any remaining queue files from this batch (even if failed)
        # to prevent infinite loops on bad articles
        for f in "${queue_files[@]}"; do
            if [[ -f "$f" ]]; then
                rm -f "$f"
                total_processed=$((total_processed + 1))
            fi
        done

        log "Progress: $total_processed / $queue_count"

        # Rate limit delay between rounds
        sleep "$DELAY"
    done

    log "Completed $mode synthesis: $total_processed articles processed"
}

# ── Main ──────────────────────────────────────────────────────────────
log "=== Lore Synthesis ==="
log "Mode: $MODE | Model: $MODEL | Workers: $WORKERS | Batch: $BATCH_SIZE | Limit: $LIMIT"
log "Log: $LOGFILE"

# Make sure binary is built
if [[ ! -f "$LORE" ]]; then
    log "Building lore..."
    cargo build --release 2>/dev/null
fi

case "$MODE" in
    compressed)
        run_synthesis "compressed" "$SYSTEM_COMPRESSED"
        ;;
    leveled)
        # Run all three levels sequentially
        for level in intro intermediate expert; do
            log "--- Starting leveled-$level ---"
            case "$level" in
                intro)        run_synthesis "leveled-intro" "$SYSTEM_LEVELED_INTRO" ;;
                intermediate) run_synthesis "leveled-intermediate" "$SYSTEM_LEVELED_INTERMEDIATE" ;;
                expert)       run_synthesis "leveled-expert" "$SYSTEM_LEVELED_EXPERT" ;;
            esac
        done
        ;;
    all)
        log "--- Starting compressed ---"
        run_synthesis "compressed" "$SYSTEM_COMPRESSED"
        log "--- Starting leveled ---"
        for level in intro intermediate expert; do
            log "--- Starting leveled-$level ---"
            case "$level" in
                intro)        run_synthesis "leveled-intro" "$SYSTEM_LEVELED_INTRO" ;;
                intermediate) run_synthesis "leveled-intermediate" "$SYSTEM_LEVELED_INTERMEDIATE" ;;
                expert)       run_synthesis "leveled-expert" "$SYSTEM_LEVELED_EXPERT" ;;
            esac
        done
        ;;
    *)
        echo "Unknown mode: $MODE"
        echo "Usage: $0 [compressed|leveled|all] [options]"
        exit 1
        ;;
esac

log "=== Done ==="
