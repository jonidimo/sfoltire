# Lightweight multi-arch (linux/amd64 + linux/arm64) CPU embedding microservice
# running Harrier-OSS-v1-0.6B quantized ONNX (~373 MB weights, 1024d, <1 GiB RSS).
FROM python:3.12-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    HF_HOME=/data/hf \
    SFOLTIRE_EMBED_CACHE=/data/embed_cache.sqlite3

RUN apt-get update \
    && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && pip install --no-cache-dir \
        "numpy>=1.26,<3" \
        "onnxruntime>=1.19,<2" \
        "tokenizers>=0.20,<1.0" \
        "huggingface_hub>=0.25,<3" \
    && useradd --uid 10001 --create-home --shell /usr/sbin/nologin embedder \
    && mkdir -p /app /data/hf \
    && chown -R embedder:embedder /app /data

WORKDIR /app
COPY --chown=embedder:embedder server.py /app/server.py

USER embedder

EXPOSE 8082

HEALTHCHECK --interval=10s --timeout=5s --start-period=180s --retries=30 \
    CMD curl -fsS http://localhost:8082/health || exit 1

ENTRYPOINT ["python3", "/app/server.py"]
CMD ["--host", "0.0.0.0", "--port", "8082"]
