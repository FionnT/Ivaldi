FROM docker:27-cli AS dockercli

FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/opt/venv/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    SDKROOT=/opt/MacOSX12.3.sdk \
    XDG_CACHE_HOME=/opt/caches \
    XWIN_CACHE_DIR=/opt/caches/cargo-xwin \
    ZIG_GLOBAL_CACHE_DIR=/opt/caches/zig

RUN mkdir -p /opt/caches

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        clang \
        curl \
        git \
        lld \
        llvm \
        python3 \
        python3-pip \
        python3-venv \
        xz-utils \
    && rm -rf /var/lib/apt/lists/*

RUN ln -sf /usr/bin/clang /usr/local/bin/clang-cl

COPY --from=dockercli /usr/local/bin/docker /usr/local/bin/docker

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path

RUN python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir \
        cargo-xwin==0.25.0 \
        cargo-zigbuild==0.25.1 \
        ziglang==0.17.1

RUN curl -fsSL -o /tmp/MacOSX12.3.sdk.tar.xz \
      https://github.com/roblabla/MacOSX-SDKs/releases/download/12.x/MacOSX12.3.sdk.tar.xz \
    && tar -xJf /tmp/MacOSX12.3.sdk.tar.xz -C /opt \
    && rm /tmp/MacOSX12.3.sdk.tar.xz

RUN cargo-xwin cache xwin

COPY build/clang-wrapper.sh /usr/local/bin/clang
RUN chmod +x /usr/local/bin/clang \
    && ln -sf /usr/local/bin/clang /usr/local/bin/clang-cl

COPY targets.toml /tmp/targets.toml
RUN python3 -c 'import tomllib; print(" ".join(dict.fromkeys(t["rust_target"] for t in tomllib.load(open("/tmp/targets.toml", "rb"))["targets"])))' > /tmp/rust-targets \
    && rustup target add $(cat /tmp/rust-targets) \
    && rm /tmp/rust-targets /tmp/targets.toml

# Warm Zig's cache for dynamic musl targets so release builds do not spend
# minutes recompiling musl libc from source. Skip when building the image
# under emulation, where Zig cannot reliably run.
ARG BUILDPLATFORM
ARG TARGETPLATFORM
RUN if [ "$BUILDPLATFORM" = "$TARGETPLATFORM" ]; then \
      mkdir -p /tmp/zig-warm/src \
      && printf '[package]\nname = "zig-warm"\nversion = "0.0.0"\nedition = "2021"\n' > /tmp/zig-warm/Cargo.toml \
      && printf 'fn main() {}\n' > /tmp/zig-warm/src/main.rs \
      && cd /tmp/zig-warm \
      && RUSTFLAGS="-C target-feature=-crt-static -C link-arg=-dynamic" cargo-zigbuild zigbuild --release --target x86_64-unknown-linux-musl \
      && RUSTFLAGS="-C target-feature=-crt-static -C link-arg=-dynamic" cargo-zigbuild zigbuild --release --target aarch64-unknown-linux-musl \
      && rm -rf /tmp/zig-warm; \
    else \
      echo "Skipping Zig cache warm-up for cross-platform image build"; \
    fi
