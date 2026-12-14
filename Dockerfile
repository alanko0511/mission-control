# syntax=docker/dockerfile:1
#
# mission-control image: the binary, ONNX Runtime and the PP-OCRv5 models
# (English and Latin) for local OCR. Every download is pinned and
# checksum-verified. CI builds it for linux/arm64 on a native runner; it
# builds for linux/amd64 the same way (TARGETARCH picks the ONNX Runtime).
# See docs/deployment.md#image.

ARG RUST_VERSION=1.95
ARG DEBIAN=trixie

# --- Rust build, dependencies cached in their own layer by cargo-chef ------
FROM lukemathwalker/cargo-chef:latest-rust-${RUST_VERSION}-slim-${DEBIAN} AS chef
WORKDIR /src

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY . .
RUN cargo build --release --locked --bin mission-control

# --- OCR runtime: ONNX Runtime and model files ------------------------------
FROM debian:${DEBIAN}-slim AS ocr
ARG TARGETARCH
# Official ONNX Runtime CPU builds (github.com/microsoft/onnxruntime
# releases). 1.31 is the version ort 2.0.0-rc.15 targets (it needs >= 1.17).
ARG ORT_VERSION=1.31.1
ARG ORT_SHA256_ARM64=5317505e2da99be65f8e2775ba3c2afd6d2961fd78aba1bd8f56159f48820c78
ARG ORT_SHA256_AMD64=c849e36a1ef3e22d4ff217b9d1ce4a3cf5b9467b975610913ae959ad5b16bdc9
# PP-OCRv5 models as published by oar-ocr; the checksums are the ones in
# oar-ocr-core 0.11.2's model registry (src/core/download/registry.rs).
ARG MODELS_URL=https://github.com/GreatV/oar-ocr/releases/download/v0.3.0
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /ocr
RUN set -eu; \
    case "$TARGETARCH" in \
      arm64) arch=aarch64; sha="$ORT_SHA256_ARM64" ;; \
      amd64) arch=x64; sha="$ORT_SHA256_AMD64" ;; \
      *) echo "unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    name="onnxruntime-linux-$arch-$ORT_VERSION"; \
    curl -fsSL -o ort.tgz "https://github.com/microsoft/onnxruntime/releases/download/v$ORT_VERSION/$name.tgz"; \
    echo "$sha  ort.tgz" | sha256sum -c -; \
    tar xzf ort.tgz; \
    mkdir -p lib; \
    cp "$name/lib/libonnxruntime.so.$ORT_VERSION" lib/libonnxruntime.so; \
    cp "$name/LICENSE" lib/LICENSE; \
    rm -rf ort.tgz "$name"
RUN set -eu; \
    mkdir -p models; cd models; \
    printf '%s  %s\n' \
      1eb7b4f7ab657ebd1c66d5f79bca7497f29768a2e3c15e52daecbba1a8e4a039 pp-ocrv5_mobile_det.onnx \
      8307465d3c9ef2ba4055c3bd0be55aafe11f518630212b7598b70ccb376028ac en_pp-ocrv5_mobile_rec.onnx \
      e025a66d31f327ba0c232e03f407ae8d105e1e709e7ccb3f408aa778c24e70d6 ppocrv5_en_dict.txt \
      e3a6bfeea1c8a01d6fccfd480a0bd363fd907f8c65931e228bb2736f5c3e142f latin_pp-ocrv5_mobile_rec.onnx \
      ccbcc45730b3fbbd9050c5bc74db6a99067141ef1035e3d14889a84a6b9b1aff ppocrv5_latin_dict.txt \
      > SHA256SUMS; \
    while read -r _ file; do curl -fsSL -o "$file" "$MODELS_URL/$file"; done < SHA256SUMS; \
    sha256sum -c SHA256SUMS

# --- Runtime -----------------------------------------------------------------
FROM debian:${DEBIAN}-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid 1000 app \
 && useradd --uid 1000 --gid 1000 --no-create-home --shell /usr/sbin/nologin app
COPY --from=ocr /ocr/lib /opt/onnxruntime
COPY --from=ocr /ocr/models /opt/mission-control/models
COPY --from=builder /src/target/release/mission-control /usr/local/bin/mission-control
ENV BIND_ADDR=0.0.0.0:8080 \
    ORIGINALS_DIR=/data/share/originals \
    OCR_MODELS_DIR=/opt/mission-control/models \
    ORT_DYLIB_PATH=/opt/onnxruntime/libonnxruntime.so
USER 1000:1000
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=6s --start-period=30s --retries=3 \
  CMD ["mission-control", "healthcheck"]
ENTRYPOINT ["mission-control"]
CMD ["serve"]
