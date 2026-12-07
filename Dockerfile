# Runtime image only. The static musl binaries are built beforehand (release workflow)
# and placed in ./dist/ as fde-server-linux-x86_64 and fde-server-linux-aarch64.
#
#   docker buildx build --platform linux/amd64,linux/arm64 -t ghcr.io/mgitclau/fde-server .

# Helper stage: runs on the build machine's own architecture (no emulation needed)
# to pick the right binary and prepare /data.
FROM --platform=$BUILDPLATFORM busybox:1.37 AS prep
ARG TARGETARCH
COPY dist/ /dist/
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) arch=x86_64 ;; \
      arm64) arch=aarch64 ;; \
      *) echo "unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    install -m 0755 "/dist/fde-server-linux-$arch" /fde-server; \
    mkdir /data; \
    chown 10001:10001 /data; \
    chmod 0750 /data

FROM scratch
LABEL org.opencontainers.image.source="https://github.com/mgitclau/fde-server" \
      org.opencontainers.image.title="FDE Server" \
      org.opencontainers.image.description="Backend for FDE Recorder"
COPY --from=prep /fde-server /fde-server
# A fresh named volume mounted on /data inherits this ownership (uid 10001).
COPY --from=prep --chown=10001:10001 /data /data
USER 10001:10001
# Listen on an unprivileged port inside the container; map it on the host (see docker-compose.yml).
ENV FDE_DATA_DIR=/data \
    FDE_PORT=8443
VOLUME /data
EXPOSE 8443
ENTRYPOINT ["/fde-server"]
CMD ["serve"]
