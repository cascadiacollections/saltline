# Multi-architecture digests; update deliberately for security fixes.
FROM ghcr.io/astral-sh/uv:0.13.13@sha256:b22461f453ec935bce4a4c3f81f6a0b108868936a28d19ba268187a561bb27af AS uv
FROM docker.io/library/rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc
COPY --from=uv /uv /uvx /usr/local/bin/
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git python3 unzip \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 developer \
    && useradd --uid 1000 --gid developer --create-home --shell /bin/bash developer \
    && chown -R developer:developer /usr/local/cargo /usr/local/rustup
# The SSH feature includes this drop-in before its main configuration.
RUN mkdir -p /etc/ssh/sshd_config.d \
    && printf '%s\n' 'PermitRootLogin no' 'PasswordAuthentication no' \
        'KbdInteractiveAuthentication no' 'AllowUsers developer' \
        > /etc/ssh/sshd_config.d/00-saltline.conf
USER developer
ENV UV_LINK_MODE=copy
ENV PATH="/home/developer/.local/bin:${PATH}"
# The runtime is installed once per image, not on every attach.
RUN uv python install 3.15.0 \
    && rustup component add rustfmt clippy
WORKDIR /workspaces/saltline
