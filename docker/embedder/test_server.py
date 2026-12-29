#!/usr/bin/env python3
"""Offline unit tests for docker/embedder/server.py (no network, no ONNX weights)."""

from __future__ import annotations

import base64
import hashlib
import json
import math
import os
from pathlib import Path
import struct
import sys
import tempfile
import threading
import unittest
from urllib.error import HTTPError
from urllib.request import Request, urlopen

sys.path.insert(0, str(Path(__file__).resolve().parent))
import server  # noqa: E402


class FakeBackend:
    """Deterministic 1024-d backend recording every encoded input string."""

    def __init__(self, model_id: str = server.DEFAULT_MODEL_ID, dimensions: int = 1024, max_tokens: int = 512):
        self.model_id = model_id
        self.runtime = "onnxruntime"
        self.device = "cpu"
        self.threads = 2
        self.dimensions = dimensions
        self.max_tokens = max_tokens
        self.recorded_inputs: list[str] = []
        self.encode_calls = 0

    def decode_tokens(self, token_ids: list[int]) -> str:
        return " ".join(f"tok{i}" for i in token_ids)

    def encode(self, texts: list[str]) -> tuple[list[list[float]], int]:
        self.encode_calls += 1
        self.recorded_inputs.extend(texts)
        out: list[list[float]] = []
        total_tokens = 0
        for text in texts:
            total_tokens += max(1, len(text.split()))
            seed = hashlib.sha256(text.encode("utf-8")).digest()
            vec = []
            for idx in range(self.dimensions):
                b = seed[idx % len(seed)]
                val = ((b + idx * 17) % 251) - 125.0
                vec.append(val / 100.0)
            out.append(vec)
        return out, total_tokens


class EmbedderServerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmpdir = tempfile.TemporaryDirectory()
        cache_path = os.path.join(self.tmpdir.name, "embed_cache.sqlite3")
        self.backend = FakeBackend()
        self.cache = server.EmbeddingCache(sqlite_path=cache_path)
        self.service = server.EmbedderService(backend=self.backend, cache=self.cache)
        self.httpd = server.create_server("127.0.0.1", 0, self.service)
        self.port = self.httpd.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=2)
        self.cache.close()
        self.tmpdir.cleanup()

    def _get(self, path: str) -> tuple[int, dict]:
        with urlopen(f"{self.base_url}{path}", timeout=5) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))

    def _post(self, path: str, payload: dict) -> tuple[int, dict]:
        data = json.dumps(payload).encode("utf-8")
        req = Request(
            f"{self.base_url}{path}",
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urlopen(req, timeout=5) as resp:
                return resp.status, json.loads(resp.read().decode("utf-8"))
        except HTTPError as err:
            return err.code, json.loads(err.read().decode("utf-8"))

    def test_health_info_and_models_endpoints(self) -> None:
        status, health = self._get("/health")
        self.assertEqual(status, 200)
        self.assertEqual(health["status"], "ok")
        self.assertEqual(health["model"], "microsoft/harrier-oss-v1-0.6b")
        self.assertEqual(health["runtime"], "onnxruntime")
        self.assertEqual(health["device"], "cpu")
        self.assertEqual(health["dimensions"], 1024)
        self.assertEqual(health["max_tokens"], 512)
        self.assertEqual(health["pooling"], "last_token")
        self.assertTrue(health["normalized"])
        self.assertIn("cache", health)

        status, info = self._get("/info")
        self.assertEqual(status, 200)
        self.assertEqual(info["model_id"], "microsoft/harrier-oss-v1-0.6b")
        self.assertEqual(info["max_input_length"], 512)

        for path in ("/v1/models", "/models"):
            status, models = self._get(path)
            self.assertEqual(status, 200)
            self.assertEqual(models["object"], "list")
            self.assertEqual(models["data"][0]["id"], "microsoft/harrier-oss-v1-0.6b")
            self.assertEqual(models["data"][0]["dimensions"], 1024)

    def test_instruct_query_only_prefix_parity_and_no_double_prefix(self) -> None:
        # 1. Query receives default Instruct prefix
        status, resp = self._post(
            "/v1/embeddings",
            {
                "model": "microsoft/harrier-oss-v1-0.6b",
                "input": "find auth middleware",
                "input_type": "query",
            },
        )
        self.assertEqual(status, 200)
        self.assertEqual(len(resp["data"][0]["embedding"]), 1024)
        expected_query = f"Instruct: {server.DEFAULT_CODE_QUERY_INSTRUCTION}\nQuery: find auth middleware"
        self.assertEqual(self.backend.recorded_inputs[-1], expected_query)

        # 2. Document stays 100% raw (no Instruct prefix)
        status, _ = self._post(
            "/v1/embeddings",
            {
                "model": "auto",
                "input": "fn verify_bearer() {}",
                "input_type": "document",
                "instruction": "must be ignored for documents",
            },
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.backend.recorded_inputs[-1], "fn verify_bearer() {}")

        # 3. Already-prefixed strict OpenAI query is NOT double-prefixed
        already_prefixed = "Instruct: Custom task.\nQuery: find auth middleware"
        status, _ = self._post(
            "/v1/embeddings",
            {
                "model": "harrier",
                "input": already_prefixed,
                "input_type": "query",
                "instruction": "Another task",
            },
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.backend.recorded_inputs[-1], already_prefixed)

    def test_mrl_truncation_l2_norm_and_base64_encoding(self) -> None:
        status, resp_float = self._post(
            "/v1/embeddings",
            {
                "model": "microsoft/harrier-oss-v1-0.6b",
                "input": "mrl vector check",
                "dimensions": 256,
                "encoding_format": "float",
            },
        )
        self.assertEqual(status, 200)
        vec = resp_float["data"][0]["embedding"]
        self.assertEqual(len(vec), 256)
        norm = math.sqrt(sum(x * x for x in vec))
        self.assertAlmostEqual(norm, 1.0, places=6)

        status, resp_b64 = self._post(
            "/v1/embeddings",
            {
                "model": "microsoft/harrier-oss-v1-0.6b",
                "input": "mrl vector check",
                "dimensions": 256,
                "encoding_format": "base64",
            },
        )
        self.assertEqual(status, 200)
        b64_str = resp_b64["data"][0]["embedding"]
        raw_bytes = base64.b64decode(b64_str)
        unpacked = list(struct.unpack("<256f", raw_bytes))
        self.assertEqual(len(unpacked), 256)
        for a, b in zip(vec, unpacked):
            self.assertAlmostEqual(a, b, places=5)

    def test_unknown_model_returns_404_for_auto_healing(self) -> None:
        status, err = self._post(
            "/v1/embeddings",
            {
                "model": "BAAI/bge-m3",
                "input": "hello",
            },
        )
        self.assertEqual(status, 404)
        self.assertEqual(err["error"]["code"], "model_not_found")

    def test_cache_hits_avoid_redundant_inference(self) -> None:
        payload = {
            "model": "microsoft/harrier-oss-v1-0.6b",
            "input": ["cached text one", "cached text two"],
            "input_type": "document",
        }
        status1, resp1 = self._post("/v1/embeddings", payload)
        self.assertEqual(status1, 200)
        calls_after_first = self.backend.encode_calls
        self.assertEqual(calls_after_first, 1)

        status2, resp2 = self._post("/v1/embeddings", payload)
        self.assertEqual(status2, 200)
        self.assertEqual(self.backend.encode_calls, calls_after_first)
        self.assertEqual(resp1["data"][0]["embedding"], resp2["data"][0]["embedding"])

        _, health = self._get("/health")
        self.assertGreaterEqual(health["cache"]["entries"], 2)
        self.assertGreaterEqual(health["cache"]["hits"], 2)
        self.assertGreaterEqual(health["cache"]["memory_hits"], 2)

    def test_tokenizer_adapter_supports_both_v0_and_v1_compiled_apis(self) -> None:
        # 1. tokenizers 0.x API (`enable_truncation` + `no_padding`, no `.compile()`)
        class FakeTokenizerV0:
            def __init__(self) -> None:
                self.trunc_max: int | None = None
                self.padding_cleared = False

            def enable_truncation(self, max_length: int) -> None:
                self.trunc_max = max_length

            def no_padding(self) -> None:
                self.padding_cleared = True

        tok_v0 = FakeTokenizerV0()
        out_v0 = server.configure_and_compile_tokenizer(tok_v0, 512)
        self.assertIs(out_v0, tok_v0)
        self.assertEqual(tok_v0.trunc_max, 512)
        self.assertTrue(tok_v0.padding_cleared)

        # 2. tokenizers 1.0+ API (NO `enable_truncation` / `no_padding`; uses `.padding = None` + `.compile()`)
        class FakeCompiledV1:
            def __init__(self, padding: object) -> None:
                self.padding = padding

        class FakeTokenizerV1:
            def __init__(self) -> None:
                self.truncation: object = None
                self.padding: object = "non-none"
                self.compiled = False

            def compile(self) -> FakeCompiledV1:
                self.compiled = True
                return FakeCompiledV1(self.padding)

        tok_v1 = FakeTokenizerV1()
        self.assertFalse(hasattr(tok_v1, "enable_truncation"))
        out_v1 = server.configure_and_compile_tokenizer(tok_v1, 512)
        self.assertIsInstance(out_v1, FakeCompiledV1)
        self.assertTrue(tok_v1.compiled)
        self.assertIsNone(tok_v1.padding)


if __name__ == "__main__":
    unittest.main()
