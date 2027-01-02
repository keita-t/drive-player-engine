# What the engine is developed with: the system and the Rust of the CI (.github/workflows), and what everyday work calls.
# What is needed once in a while is left out, since everyone would wait for it: docs/setup/README.md says how to add it.
FROM mcr.microsoft.com/devcontainers/base:ubuntu-24.04

# For, in this order: FFmpeg and the crates, the documents' check, crates/cpal, pull requests.
RUN apt-get update -q \
    && DEBIAN_FRONTEND=noninteractive apt-get install -qy --no-install-recommends \
        build-essential nasm pkg-config \
        python3 \
        libasound2-dev libasound2-plugins \
        gh \
    && rm -rf /var/lib/apt/lists/*

# There is no sound device in here. What is played goes to the sound server outside (devcontainer.json).
COPY asound.conf /etc/asound.conf

USER vscode
ENV PATH=/home/vscode/.cargo/bin:$PATH

# The version the workflows name.
ARG RUST_VERSION=1.101.0
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal \
        --default-toolchain "$RUST_VERSION" --component rustfmt,clippy,llvm-tools,rust-src

# Everything that is built goes here, and nothing of it among the sources: that directory is the one outside, where another
# system may have built its own. It becomes a volume, which takes over its owner from the image.
RUN mkdir ~/build
ENV CARGO_TARGET_DIR=/home/vscode/build/target DPE_BUILD_DIR=/home/vscode/build

# Private volumes for those who work with Claude Code or Codex. Their state includes credentials and personal instructions.
RUN mkdir -m 700 ~/.claude ~/.codex ~/.agents && mkdir -m 700 ~/.agents/skills
