FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS verified
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl gnupg debsig-verify libprotobuf-dev protobuf-compiler protobuf-compiler-grpc \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /package
# Pin the package and signing material independently; fail before installation.
# renovate: datasource=github-release-attachments depName=ProtonMail/proton-bridge
ARG BRIDGE_VERSION=v3.27.3
ARG BRIDGE_SHA256=ebdb6a5a7fbe0671e474f9be313c973efef13087fab8441ad89021fa90d8e789
RUN curl --fail --location --proto '=https' --tlsv1.2 \
      "https://github.com/ProtonMail/proton-bridge/releases/download/${BRIDGE_VERSION}/protonmail-bridge_${BRIDGE_VERSION#v}-1_amd64.deb" -o bridge.deb \
    && curl --fail --location --proto '=https' https://proton.me/download/bridge/bridge_pubkey.gpg -o bridge_pubkey.gpg \
    && curl --fail --location --proto '=https' https://proton.me/download/bridge/bridge.pol -o bridge.pol \
    && echo "$BRIDGE_SHA256  bridge.deb" | sha256sum -c - \
    && echo 'd5279ed2dc52ffad8875569df0bcca45bd7448bf737fe79722762337e204c221  bridge_pubkey.gpg' | sha256sum -c - \
    && echo '560533c0c001501218569b8fc39b3f28c79adec025df327cac341f20cfd89cfa  bridge.pol' | sha256sum -c - \
    && mkdir -p /usr/share/debsig/keyrings/E2C75D68E6234B07 /etc/debsig/policies/E2C75D68E6234B07 \
    && gpg --batch --dearmor --output /usr/share/debsig/keyrings/E2C75D68E6234B07/debsig.gpg bridge_pubkey.gpg \
    && cp bridge.pol /etc/debsig/policies/E2C75D68E6234B07/bridge.pol \
    && debsig-verify bridge.deb

# Generate Python stubs from the same upstream release as the verified binary.
RUN curl --fail --location --proto '=https' --tlsv1.2 \
      "https://raw.githubusercontent.com/ProtonMail/proton-bridge/${BRIDGE_VERSION}/internal/frontend/grpc/bridge.proto" -o bridge.proto \
    && echo '4a37280288048518e2a236d205110e94fa2cd073833264760d2828b1ee25f187  bridge.proto' | sha256sum -c - \
    && mkdir /stubs \
    && protoc -I. -I/usr/include --python_out=/stubs --grpc_out=/stubs \
       --plugin=protoc-gen-grpc=/usr/bin/grpc_python_plugin bridge.proto

RUN printf '%s' "$BRIDGE_VERSION" > /stubs/bridge-version

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
COPY --from=verified /package/bridge.deb /tmp/bridge.deb
RUN test "$(dpkg --print-architecture)" = amd64 \
    && apt-get update \
    && apt-get install -y --no-install-recommends /tmp/bridge.deb ca-certificates gnupg pass openssl util-linux tini python3-grpcio python3-protobuf \
    && rm -rf /var/lib/apt/lists/* /tmp/bridge.deb \
    && groupadd --gid 10002 bridge \
    && useradd --uid 10002 --gid 10002 --create-home --home-dir /home/bridge bridge \
    && chmod 700 /home/bridge \
    && install -d -o 10002 -g 10001 -m 2750 /run/guided-mail /run/bridge-control \
    && touch /run/guided-mail/.volume /run/bridge-control/.volume
COPY --from=verified /stubs/ /opt/proton-dashboard/
COPY guided/*.py /opt/proton-dashboard/
COPY --chmod=755 entrypoint.sh /usr/local/bin/bridge-entrypoint
ENV HOME=/home/bridge GNUPGHOME=/home/bridge/.gnupg PASSWORD_STORE_DIR=/home/bridge/.password-store
USER 10002:10002
WORKDIR /home/bridge
ENTRYPOINT ["/usr/bin/tini", "--", "bridge-entrypoint"]
