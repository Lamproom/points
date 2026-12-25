# The environment Points' heavy jobs (cargo build, clippy, test) run in on a
# Switchyard place (.yard.toml): Rust at this desk's version and the GTK4 and
# gtk4-layer-shell headers points-board builds against. No code is in it; the
# run mounts the synced tree at /src. Tests start the daemon against shell
# stand-ins for pw-dump, wpctl and friends, so no PipeWire is needed.
FROM rust:1.100.1-slim-trixie
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libgtk-4-dev libgtk4-layer-shell-dev procps \
 && rm -rf /var/lib/apt/lists/*
# The pre-push hook runs rustfmt and clippy; the slim image ships neither.
RUN rustup component add clippy rustfmt
# Jobs run as the place user, who can't write the image's /usr/local/cargo, so
# downloaded crates go in a folder of the tree that .yard.toml keeps between
# runs; the toolchain itself stays where the image put it.
ENV CARGO_HOME=/src/.yard-cargo \
    PATH=/usr/local/cargo/bin:$PATH
