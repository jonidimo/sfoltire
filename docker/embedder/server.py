#!/usr/bin/env python3
"""Lightweight OpenAI-compatible CPU embedding microservice for sfoltire.

Serves Harrier-OSS-v1-0.6B quantized ONNX (~373 MB) via onnxruntime with
InstructQueryOnly prefix parity, last-token pooling, optional MRL truncation,
L2 normalization, and in-memory + SQLite caching.
"""

from __future__ import annotations

import argparse
import base64
from collections import OrderedDict
import hashlib
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import sqlite3
import struct
import threading
import time
from typing import Any
from urllib.parse import urlparse

DEFAULT_REPO_ID = "onnx-community/harrier-oss-v1-0.6b-ONNX"
DEFAULT_TOKENIZER_FALLBACK_REPO = "microsoft/harrier-oss-v1-0.6b"
DEFAULT_MODEL_ID = "microsoft/harrier-oss-v1-0.6b"
DEFAULT_DIMENSIONS = 1024
DEFAULT_MAX_TOKENS = 512
DEFAULT_MAX_FORWARD_TOKENS = 768
DEFAULT_MEM_CACHE_SIZE = 4096

# Exact match with `embed::CODE_QUERY_INSTRUCTION` in Rust.
DEFAULT_CODE_QUERY_INSTRUCTION = (
    "Given a code search query, retrieve relevant code snippets, symbols, "
    "and technical documentation."
)

ALLOWED_DOWNLOAD_PATTERNS = [
    "onnx/model_quantized.onnx",
    "onnx/model_quantized.onnx_data",
    "tokenizer.json",
    "config.json",
    "tokenizer_config.json",
]

ACCEPTED_MODEL_ALIASES = frozenset(
    {
        "microsoft/harrier-oss-v1-0.6b",
        "harrier-oss-v1-0.6b",
        "harrier",
        "auto",
        "default",
    }
)


def read_rss_mb() -> float | None:
    """Return current process RSS in MiB on Linux without external deps."""
    try:
        with open("/proc/self/status", "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("VmRSS:"):
                    kb = float(line.split()[1])
                    return round(kb / 1024.0, 2)
    except OSError:
        return None
    return None


def prepare_text(
    text: str,
    input_type: str | None = None,
    instruction: str | None = None,
    prompt: str | None = None,
) -> str:
    """Apply strict InstructQueryOnly prefix parity.

    - `input_type == "query"`: prepend `Instruct: {task}\\nQuery: ` only if
      the text does not already start with `Instruct:` (preventing double
      prefixing when a strict OpenAI client already formatted the query).
    - `input_type == "document"` (or absent without `prompt`): raw text.
    - Explicit `prompt` without `input_type == "document"`: prepend `prompt`
      if not already present.
    """
    kind = (input_type or "").strip().lower()
    if kind == "query":
        if text.lstrip().startswith("Instruct:"):
            return text
        task = (instruction or DEFAULT_CODE_QUERY_INSTRUCTION).strip()
        if not task:
            task = DEFAULT_CODE_QUERY_INSTRUCTION
        return f"Instruct: {task}\nQuery: {text}"
    if kind == "document" or not prompt:
        return text
    if text.startswith(prompt):
        return text
    return f"{prompt}{text}"


def normalize_and_truncate(vec: list[float], dimensions: int | None) -> list[float]:
    """Optional MRL truncation followed by exact L2 normalization."""
    out = vec[:dimensions] if dimensions is not None and dimensions < len(vec) else list(vec)
    norm = math.sqrt(sum(x * x for x in out))
    if norm > 1e-12 and math.isfinite(norm):
        inv = 1.0 / norm
        return [x * inv for x in out]
    return out


class EmbeddingCache:
    """Thread-safe LRU in-memory cache with optional SQLite persistence."""

    def __init__(self, sqlite_path: str | None = None, max_memory_entries: int = DEFAULT_MEM_CACHE_SIZE):
        self._lock = threading.Lock()
        self._max_mem = max(64, max_memory_entries)
        self._mem: OrderedDict[str, list[float]] = OrderedDict()
        self._hits = 0
        self._memory_hits = 0
        self._conn: sqlite3.Connection | None = None
        self._total_entries = 0

        if sqlite_path:
            path = Path(sqlite_path)
            path.parent.mkdir(parents=True, exist_ok=True)
            self._conn = sqlite3.connect(str(path), check_same_thread=False)
            self._conn.execute("PRAGMA journal_mode=WAL")
            self._conn.execute("PRAGMA synchronous=NORMAL")
            self._conn.execute(
                """
                CREATE TABLE IF NOT EXISTS embed_cache (
                    cache_key TEXT PRIMARY KEY,
                    dim INTEGER NOT NULL,
                    vec BLOB NOT NULL
                )
                """
            )
            self._conn.commit()
            row = self._conn.execute("SELECT COUNT(*) FROM embed_cache").fetchone()
            self._total_entries = int(row[0]) if row else 0

    @staticmethod
    def make_key(model_id: str, prepared_text: str, dim: int) -> str:
        h = hashlib.sha256()
        h.update(model_id.encode("utf-8"))
        h.update(b"\x00")
        h.update(str(dim).encode("ascii"))
        h.update(b"\x00")
        h.update(prepared_text.encode("utf-8"))
        return h.hexdigest()

    def get(self, key: str) -> list[float] | None:
        with self._lock:
            vec = self._mem.get(key)
            if vec is not None:
                self._mem.move_to_end(key)
                self._hits += 1
                self._memory_hits += 1
                return list(vec)
            if self._conn is not None:
                row = self._conn.execute(
                    "SELECT dim, vec FROM embed_cache WHERE cache_key = ?",
                    (key,),
                ).fetchone()
                if row is not None:
                    dim, blob = int(row[0]), row[1]
                    unpacked = list(struct.unpack(f"<{dim}f", blob))
                    self._put_mem_unlocked(key, unpacked)
                    self._hits += 1
                    return list(unpacked)
            return None

    def put(self, key: str, vec: list[float]) -> None:
        self.put_many([(key, vec)])

    def put_many(self, items: list[tuple[str, list[float]]]) -> None:
        if not items:
            return
        with self._lock:
            rows = []
            for key, vec in items:
                self._put_mem_unlocked(key, vec)
                if self._conn is not None:
                    rows.append((key, len(vec), struct.pack(f"<{len(vec)}f", *vec)))
            if self._conn is not None:
                self._conn.executemany(
                    "INSERT OR REPLACE INTO embed_cache (cache_key, dim, vec) VALUES (?, ?, ?)",
                    rows,
                )
                self._conn.commit()
            else:
                self._total_entries = len(self._mem)

    def _put_mem_unlocked(self, key: str, vec: list[float]) -> None:
        self._mem[key] = list(vec)
        self._mem.move_to_end(key)
        while len(self._mem) > self._max_mem:
            self._mem.popitem(last=False)

    def stats(self) -> dict[str, int]:
        with self._lock:
            if self._conn is not None:
                row = self._conn.execute("SELECT COUNT(*) FROM embed_cache").fetchone()
                self._total_entries = int(row[0]) if row else self._total_entries
                entries = self._total_entries
            else:
                entries = len(self._mem)
            return {
                "entries": entries,
                "hits": self._hits,
                "memory_hits": self._memory_hits,
            }

    def close(self) -> None:
        with self._lock:
            if self._conn is not None:
                self._conn.close()
                self._conn = None


def configure_and_compile_tokenizer(raw_tokenizer: Any, max_tokens: int) -> Any:
    """Configure right-truncation + no-padding across both `tokenizers` 0.x and 1.x.

    - `tokenizers < 1.0`: mutates `Tokenizer` via `.enable_truncation(...)` and
      `.no_padding()` and returns it directly.
    - `tokenizers >= 1.0`: `enable_truncation()` / `no_padding()` were removed and
      `Tokenizer` was split into editable config (`Tokenizer`) + runtime
      (`CompiledTokenizer` via `.compile()`). Assigns `Truncation(max_length=...)`,
      clears `.padding = None`, and compiles when `.compile()` is present.
    """
    if hasattr(raw_tokenizer, "enable_truncation"):
        raw_tokenizer.enable_truncation(max_length=max_tokens)
        if hasattr(raw_tokenizer, "no_padding"):
            raw_tokenizer.no_padding()
        return raw_tokenizer

    try:
        from tokenizers import Truncation  # type: ignore[attr-defined]

        raw_tokenizer.truncation = Truncation(max_length=max_tokens)
    except Exception:
        if hasattr(raw_tokenizer, "truncation") and isinstance(
            getattr(raw_tokenizer, "truncation", None), dict
        ):
            raw_tokenizer.truncation = {"max_length": max_tokens}

    if hasattr(raw_tokenizer, "padding"):
        try:
            raw_tokenizer.padding = None
        except Exception:
            pass

    compile_fn = getattr(raw_tokenizer, "compile", None)
    if callable(compile_fn):
        return compile_fn()
    return raw_tokenizer


class HarrierOnnxBackend:
    """CPU ONNX Runtime backend for Harrier-OSS-v1-0.6B quantized weights."""

    def __init__(
        self,
        repo_id: str = DEFAULT_REPO_ID,
        model_id: str = DEFAULT_MODEL_ID,
        threads: int = 4,
        max_tokens: int = DEFAULT_MAX_TOKENS,
        max_forward_tokens: int = DEFAULT_MAX_FORWARD_TOKENS,
    ):
        import numpy as np
        import onnxruntime as ort
        from huggingface_hub import snapshot_download
        from tokenizers import Tokenizer

        self._np = np
        self.model_id = model_id
        self.runtime = "onnxruntime"
        self.device = "cpu"
        self.threads = max(1, int(threads))
        self.dimensions = DEFAULT_DIMENSIONS
        self.max_tokens = max(1, int(max_tokens))
        self.max_forward_tokens = max(self.max_tokens, int(max_forward_tokens))

        local_dir = Path(
            snapshot_download(
                repo_id=repo_id,
                allow_patterns=ALLOWED_DOWNLOAD_PATTERNS,
            )
        )
        onnx_path = local_dir / "onnx" / "model_quantized.onnx"
        if not onnx_path.is_file():
            raise FileNotFoundError(f"ONNX model not found at {onnx_path}")

        tokenizer_path = local_dir / "tokenizer.json"
        if not tokenizer_path.is_file():
            fallback_dir = Path(
                snapshot_download(
                    repo_id=DEFAULT_TOKENIZER_FALLBACK_REPO,
                    allow_patterns=["tokenizer.json"],
                )
            )
            tokenizer_path = fallback_dir / "tokenizer.json"
        if not tokenizer_path.is_file():
            raise FileNotFoundError(f"tokenizer.json not found in {repo_id} or fallback repo")

        raw_tok = Tokenizer.from_file(str(tokenizer_path))
        pad_id = raw_tok.token_to_id("<|endoftext|>")
        if pad_id is None:
            pad_id = raw_tok.token_to_id("<pad>")
        self.tokenizer = configure_and_compile_tokenizer(raw_tok, self.max_tokens)
        if pad_id is None and hasattr(self.tokenizer, "token_to_id"):
            pad_id = self.tokenizer.token_to_id("<|endoftext|>")
            if pad_id is None:
                pad_id = self.tokenizer.token_to_id("<pad>")
        self.pad_token_id = int(pad_id) if pad_id is not None else 0

        sess_options = ort.SessionOptions()
        sess_options.enable_cpu_mem_arena = False
        sess_options.enable_mem_pattern = False
        sess_options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
        sess_options.intra_op_num_threads = self.threads
        sess_options.inter_op_num_threads = 1

        self.session = ort.InferenceSession(
            str(onnx_path),
            sess_options=sess_options,
            providers=["CPUExecutionProvider"],
        )
        self._input_names = {inp.name for inp in self.session.get_inputs()}
        self._infer_lock = threading.Lock()

    def decode_tokens(self, token_ids: list[int]) -> str:
        try:
            return self.tokenizer.decode(token_ids, skip_special_tokens=True)
        except TypeError:
            return self.tokenizer.decode(token_ids)

    def encode(self, texts: list[str]) -> tuple[list[list[float]], int]:
        if not texts:
            return [], 0
        np = self._np
        encodings = self.tokenizer.encode_batch(texts)
        token_lists = [
            list(enc.ids[: self.max_tokens]) if enc.ids else [self.pad_token_id]
            for enc in encodings
        ]
        total_tokens = sum(len(ids) for ids in token_lists)

        # Pack by token budget (`max_forward_tokens`) to keep RSS bounded (< 1 GiB).
        indexed = sorted(enumerate(token_lists), key=lambda item: len(item[1]))
        results: list[list[float] | None] = [None] * len(texts)

        batch: list[tuple[int, list[int]]] = []
        max_len = 0

        def flush(items: list[tuple[int, list[int]]]) -> None:
            if not items:
                return
            bsz = len(items)
            seq_len = max(len(ids) for _, ids in items)
            input_ids = np.full((bsz, seq_len), self.pad_token_id, dtype=np.int64)
            mask = np.zeros((bsz, seq_len), dtype=np.int64)
            for row_idx, (_, ids) in enumerate(items):
                n = len(ids)
                input_ids[row_idx, :n] = ids
                mask[row_idx, :n] = 1

            feeds: dict[str, Any] = {
                "input_ids": input_ids,
                "attention_mask": mask,
            }
            if "position_ids" in self._input_names:
                pos = np.cumsum(mask, axis=1) - 1
                pos = np.where(mask > 0, pos, 0).astype(np.int64)
                feeds["position_ids"] = pos
            if "token_type_ids" in self._input_names:
                feeds["token_type_ids"] = np.zeros((bsz, seq_len), dtype=np.int64)

            with self._infer_lock:
                outputs = self.session.run(None, feeds)

            hidden = outputs[0]
            if hidden.ndim == 3:
                # Last non-padding token pooling (Harrier / Qwen3 causal pooling).
                lengths = np.maximum(mask.sum(axis=1) - 1, 0)
                pooled = hidden[np.arange(bsz), lengths]
            else:
                pooled = hidden

            for row_idx, (orig_idx, _) in enumerate(items):
                results[orig_idx] = pooled[row_idx].astype(np.float32).tolist()

        for orig_idx, ids in indexed:
            new_max = max(max_len, len(ids))
            if batch and (len(batch) + 1) * new_max > self.max_forward_tokens:
                flush(batch)
                batch = [(orig_idx, ids)]
                max_len = len(ids)
            else:
                batch.append((orig_idx, ids))
                max_len = new_max
        flush(batch)

        return [v if v is not None else [0.0] * self.dimensions for v in results], total_tokens


class EmbedderService:
    """Protocol/business logic separated from HTTP transport for testability."""

    def __init__(self, backend: Any, cache: EmbeddingCache | None = None):
        self.backend = backend
        self.cache = cache if cache is not None else EmbeddingCache()
        self.started_at = time.monotonic()

    def is_accepted_model(self, requested: str | None) -> bool:
        if requested is None:
            return True
        name = requested.strip().lower()
        if not name:
            return True
        if name in ACCEPTED_MODEL_ALIASES:
            return True
        backend_id = str(getattr(self.backend, "model_id", DEFAULT_MODEL_ID)).lower()
        tail = backend_id.rsplit("/", 1)[-1]
        return name in {backend_id, tail}

    def health_payload(self) -> dict[str, Any]:
        return {
            "status": "ok",
            "model": self.backend.model_id,
            "runtime": getattr(self.backend, "runtime", "onnxruntime"),
            "device": getattr(self.backend, "device", "cpu"),
            "threads": int(getattr(self.backend, "threads", 1)),
            "rss_mb": read_rss_mb(),
            "dimensions": int(self.backend.dimensions),
            "max_tokens": int(self.backend.max_tokens),
            "pooling": "last_token",
            "normalized": True,
            "uptime_seconds": round(time.monotonic() - self.started_at, 2),
            "cache": self.cache.stats(),
        }

    def info_payload(self) -> dict[str, Any]:
        return {
            "model_id": self.backend.model_id,
            "max_input_length": int(self.backend.max_tokens),
        }

    def models_payload(self) -> dict[str, Any]:
        return {
            "object": "list",
            "data": [
                {
                    "id": self.backend.model_id,
                    "object": "model",
                    "owned_by": "sfoltire",
                    "dimensions": int(self.backend.dimensions),
                }
            ],
        }

    def _normalize_inputs(self, raw_input: Any) -> list[str]:
        if isinstance(raw_input, str):
            return [raw_input]
        if isinstance(raw_input, list):
            if not raw_input:
                return []
            if all(isinstance(x, str) for x in raw_input):
                return list(raw_input)
            if all(isinstance(x, int) and not isinstance(x, bool) for x in raw_input):
                return [self.backend.decode_tokens(raw_input)]
            if all(
                isinstance(row, list)
                and all(isinstance(x, int) and not isinstance(x, bool) for x in row)
                for row in raw_input
            ):
                return [self.backend.decode_tokens(row) for row in raw_input]
        raise ValueError("`input` must be a string, list[str], list[int], or list[list[int]]")

    def handle_embeddings(self, body: dict[str, Any]) -> tuple[int, dict[str, Any]]:
        if not isinstance(body, dict):
            return HTTPStatus.BAD_REQUEST, {"error": {"message": "JSON object required"}}

        requested_model = body.get("model")
        if requested_model is not None and not isinstance(requested_model, str):
            return HTTPStatus.BAD_REQUEST, {"error": {"message": "`model` must be a string"}}
        if not self.is_accepted_model(requested_model):
            return HTTPStatus.NOT_FOUND, {
                "error": {
                    "message": f"model '{requested_model}' is not served; active model is '{self.backend.model_id}'",
                    "type": "invalid_request_error",
                    "code": "model_not_found",
                }
            }

        if "input" not in body:
            return HTTPStatus.BAD_REQUEST, {"error": {"message": "missing required field `input`"}}
        try:
            raw_texts = self._normalize_inputs(body["input"])
        except ValueError as exc:
            return HTTPStatus.BAD_REQUEST, {"error": {"message": str(exc)}}

        max_dim = int(self.backend.dimensions)
        dimensions = body.get("dimensions")
        if dimensions is not None:
            if not isinstance(dimensions, int) or isinstance(dimensions, bool) or dimensions < 1 or dimensions > max_dim:
                return HTTPStatus.BAD_REQUEST, {
                    "error": {"message": f"`dimensions` must be an integer between 1 and {max_dim}"}
                }
        target_dim = dimensions if dimensions is not None else max_dim

        encoding_format = body.get("encoding_format", "float")
        if encoding_format not in ("float", "base64"):
            return HTTPStatus.BAD_REQUEST, {
                "error": {"message": "`encoding_format` must be 'float' or 'base64'"}
            }

        input_type = body.get("input_type")
        instruction = body.get("instruction")
        prompt = body.get("prompt")
        for field_name, field_val in (
            ("input_type", input_type),
            ("instruction", instruction),
            ("prompt", prompt),
        ):
            if field_val is not None and not isinstance(field_val, str):
                return HTTPStatus.BAD_REQUEST, {
                    "error": {"message": f"`{field_name}` must be a string"}
                }

        prepared = [
            prepare_text(text, input_type=input_type, instruction=instruction, prompt=prompt)
            for text in raw_texts
        ]

        vectors: list[list[float] | None] = [None] * len(prepared)
        missing_indices: list[int] = []
        missing_texts: list[str] = []
        keys: list[str] = []

        for idx, text in enumerate(prepared):
            key = EmbeddingCache.make_key(self.backend.model_id, text, target_dim)
            keys.append(key)
            cached = self.cache.get(key)
            if cached is not None:
                vectors[idx] = cached
            else:
                missing_indices.append(idx)
                missing_texts.append(text)

        prompt_tokens = 0
        if missing_texts:
            raw_vecs, prompt_tokens = self.backend.encode(missing_texts)
            to_store: list[tuple[str, list[float]]] = []
            for idx, raw_vec in zip(missing_indices, raw_vecs):
                normed = normalize_and_truncate(raw_vec, target_dim)
                vectors[idx] = normed
                to_store.append((keys[idx], normed))
            self.cache.put_many(to_store)

        data_items = []
        for idx, vec in enumerate(vectors):
            final_vec = vec if vec is not None else [0.0] * target_dim
            if encoding_format == "base64":
                packed = struct.pack(f"<{len(final_vec)}f", *final_vec)
                emb_value: Any = base64.b64encode(packed).decode("ascii")
            else:
                emb_value = final_vec
            data_items.append(
                {
                    "object": "embedding",
                    "index": idx,
                    "embedding": emb_value,
                }
            )

        return HTTPStatus.OK, {
            "object": "list",
            "model": self.backend.model_id,
            "data": data_items,
            "usage": {
                "prompt_tokens": prompt_tokens,
                "total_tokens": prompt_tokens,
            },
        }


def make_handler(service: EmbedderService) -> type[BaseHTTPRequestHandler]:
    class EmbedderHTTPHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            # Keep container logs concise; skip per-request noise.
            return

        def _send_json(self, status: int, payload: dict[str, Any]) -> None:
            raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
            self.send_response(int(status))
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:  # noqa: N802
            path = urlparse(self.path).path.rstrip("/") or "/"
            if path == "/health":
                self._send_json(HTTPStatus.OK, service.health_payload())
            elif path == "/info":
                self._send_json(HTTPStatus.OK, service.info_payload())
            elif path in ("/v1/models", "/models"):
                self._send_json(HTTPStatus.OK, service.models_payload())
            else:
                self._send_json(HTTPStatus.NOT_FOUND, {"error": {"message": "not found"}})

        def do_POST(self) -> None:  # noqa: N802
            path = urlparse(self.path).path.rstrip("/") or "/"
            if path not in ("/v1/embeddings", "/embeddings"):
                self._send_json(HTTPStatus.NOT_FOUND, {"error": {"message": "not found"}})
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": {"message": "invalid Content-Length"}})
                return
            if length < 0:
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": {"message": "invalid Content-Length"}})
                return
            if length > 16 * 1024 * 1024:
                self._send_json(
                    HTTPStatus.REQUEST_ENTITY_TOO_LARGE,
                    {"error": {"message": "request body exceeds 16 MiB limit"}},
                )
                return
            raw_body = self.rfile.read(length) if length > 0 else b"{}"
            try:
                payload = json.loads(raw_body.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": {"message": f"invalid JSON: {exc}"}})
                return

            try:
                status, resp = service.handle_embeddings(payload)
            except Exception as exc:  # noqa: BLE001
                self._send_json(
                    HTTPStatus.INTERNAL_SERVER_ERROR,
                    {"error": {"message": f"internal embedder error: {exc}"}},
                )
                return
            self._send_json(status, resp)

    return EmbedderHTTPHandler


def create_server(
    host: str,
    port: int,
    service: EmbedderService,
) -> ThreadingHTTPServer:
    return ThreadingHTTPServer((host, port), make_handler(service))


def main() -> None:
    parser = argparse.ArgumentParser(description="sfoltire lightweight Harrier ONNX embedder")
    parser.add_argument("--host", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=8082)
    parser.add_argument("--repo-id", default=os.environ.get("SFOLTIRE_EMBED_REPO", DEFAULT_REPO_ID))
    parser.add_argument("--model-id", default=os.environ.get("SFOLTIRE_EMBED_MODEL_ID", DEFAULT_MODEL_ID))
    parser.add_argument(
        "--threads",
        type=int,
        default=int(os.environ.get("SFOLTIRE_EMBED_THREADS", "4")),
    )
    parser.add_argument(
        "--max-tokens",
        type=int,
        default=int(os.environ.get("SFOLTIRE_EMBED_MAX_TOKENS", str(DEFAULT_MAX_TOKENS))),
    )
    parser.add_argument(
        "--max-forward-tokens",
        type=int,
        default=int(os.environ.get("SFOLTIRE_EMBED_MAX_FORWARD_TOKENS", str(DEFAULT_MAX_FORWARD_TOKENS))),
    )
    parser.add_argument(
        "--cache-path",
        default=os.environ.get("SFOLTIRE_EMBED_CACHE", ""),
    )
    args = parser.parse_args()

    backend = HarrierOnnxBackend(
        repo_id=args.repo_id,
        model_id=args.model_id,
        threads=args.threads,
        max_tokens=args.max_tokens,
        max_forward_tokens=args.max_forward_tokens,
    )
    cache = EmbeddingCache(sqlite_path=args.cache_path or None)
    service = EmbedderService(backend=backend, cache=cache)
    server = create_server(args.host, args.port, service)
    print(
        f"sfoltire-embedder listening on http://{args.host}:{args.port} "
        f"(model={backend.model_id}, dim={backend.dimensions}, threads={backend.threads})",
        flush=True,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        cache.close()


if __name__ == "__main__":
    main()
