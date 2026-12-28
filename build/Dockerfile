ARG BASE_IMAGE
FROM ${BASE_IMAGE}

# manylinux/musllinux images provide the target libc, compiler toolchain,
# Python for smoke tests, and auditwheel. Rustup is installed here so the
# launcher/CLI build uses a pinned stable toolchain in the target environment.
ARG RUST_TARGET

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path \
    && rustup target add "${RUST_TARGET}"
