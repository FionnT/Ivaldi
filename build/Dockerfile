ARG BASE_IMAGE
FROM ${BASE_IMAGE}

# manylinux/musllinux images already contain uv. It provisions the build-time
# Python interpreters and the maturin virtualenv. Rustup is installed here so
# the launcher and maturin builds use the same toolchain and target environment.
ARG RUST_TARGET
ARG PYTHON_VERSIONS="3.11 3.14t 3.15t"

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    UV_CACHE_DIR=/opt/uv/cache \
    UV_PYTHON_INSTALL_DIR=/opt/uv/python

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path \
    && rustup target add "${RUST_TARGET}" \
    && uv python install ${PYTHON_VERSIONS} \
    && uv cache clean
