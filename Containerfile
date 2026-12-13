# Multi-stage build for wetware
# Works with: podman build -t wetware:latest .
#         or: docker build -t wetware:latest -f Containerfile .
# Requires Docker BuildKit (Dockerfile frontend 1.2+) or Podman 4.1+.
# First run `make fhs` to produce the validated kernel, status and welcome inputs.
# This recipe builds the Host and consumes those exact canonical producer bytes.

# ── Stage 1: Builder ─────────────────────────────────────────────────
FROM rust:bookworm@sha256:49b7b30d7c9511319995d1d5f6ad7a1859588064d6d8cb67dac487c548d71d86 AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        cmake \
        curl \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

COPY scripts/install-capnp.sh /tmp/install-capnp.sh
RUN bash /tmp/install-capnp.sh && rm /tmp/install-capnp.sh

WORKDIR /usr/src/app

# Resolve the host toolchain before source changes invalidate the build layer.
COPY rust-toolchain.toml ./
RUN rustup show active-toolchain

# ── Full source build ────────────────────────────────────────────────
COPY . .

# Declare provenance after toolchain installation so SHA changes reuse setup.
ARG WW_BUILD_GIT_SHA=unknown
ENV WW_BUILD_GIT_SHA=${WW_BUILD_GIT_SHA}

# Reuse native Cargo dependencies. Stage from the canonical inputs in this
# context; rebuilding P3 here would create a second independent package producer.
# Refresh local source timestamps when the source layer changes.
RUN --mount=type=cache,id=wetware-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=wetware-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=wetware-target,target=/usr/src/app/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
    && mkdir -p /out \
    && cargo run --locked --example stage_fhs -- stage \
       std/kernel/bin/main.wasm std/status/bin/status.wasm examples/welcome/bin/welcome.wasm /out/fhs \
    && cargo build --release --locked \
    && cp target/release/ww /out/ww \
    && mkdir -p /out/home/.ww \
    && chown -R 1000:1000 /out/home

# ── Stage 2: Runtime ─────────────────────────────────────────────────
FROM gcr.io/distroless/cc-debian12@sha256:e5d81ddde149641e2a9ba55be4545bc125c67de07508b03ba4c22e6eb0ded5aa

COPY --from=builder /out/ww /usr/local/bin/ww

# Canonical immutable FHS stays outside the writable HOME volume.
COPY --from=builder /out/fhs/ /usr/share/wetware/kernel/
COPY --from=builder --chown=1000:1000 /out/home/ /home/ww/
ENV HOME=/home/ww
ENV WW_FHS_ROOT=/usr/share/wetware/kernel
WORKDIR /home/ww
VOLUME ["/home/ww"]

USER 1000:1000
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/ww"]
CMD ["boot"]
