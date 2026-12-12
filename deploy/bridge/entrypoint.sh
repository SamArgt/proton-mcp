#!/bin/sh
set -eu
umask 077

fail() { echo "Bridge wrapper: $1" >&2; exit 1; }
binary=/usr/lib/protonmail/bridge/bridge
case "${1:-}" in
    --version) exec "$binary" --version ;;
    ''|--dashboard|--cli|--check-keychain|--export-cert) ;;
    *) fail 'supported modes: --dashboard, --cli, --check-keychain, --export-cert, --version, or no arguments' ;;
esac
[ "$#" -le 1 ] || fail 'only one mode is allowed'
HOME=/home/bridge
if [ "${PROTON_MCP_KUBERNETES:-}" = 1 ]; then
    python3 -B /opt/proton-dashboard/volumes.py
    HOME=/home/bridge/data
fi
export HOME GNUPGHOME="$HOME/.gnupg" PASSWORD_STORE_DIR="$HOME/.password-store"
cd "$HOME"
[ -w "$HOME" ] || fail 'the Bridge volume must be writable by UID/GID 10002:10002'
# Prevent the service and maintenance commands from modifying one Bridge home concurrently.
exec 9>"$HOME/.wrapper.lock"
flock -n 9 || fail 'this Bridge volume is already in use; stop its service before opening the CLI'

mkdir -p "$GNUPGHOME" "$PASSWORD_STORE_DIR" "$HOME/export"
chmod 700 "$GNUPGHOME" "$PASSWORD_STORE_DIR" "$HOME/export"
if [ ! -f "$PASSWORD_STORE_DIR/.gpg-id" ]; then
    # Never silently replace a lost key for an existing vault/password store.
    [ ! -d "$HOME/.config/protonmail" ] || fail 'existing Bridge state has no pass identity; restore the full volume backup'
    [ -z "$(find "$PASSWORD_STORE_DIR" -name '*.gpg' -print -quit)" ] || fail 'password store has no identity; restore its key configuration'
    keys=$(gpg --batch --with-colons --list-secret-keys 2>/dev/null | awk -F: '$1 == "fpr" { print $10; exit }')
    if [ -z "$keys" ]; then
        gpg --batch --pinentry-mode loopback --passphrase '' --quick-generate-key \
            'Proton MCP local keychain' rsa3072 encr 0 >/dev/null 2>&1 \
            || fail 'could not initialize the local keychain'
        keys=$(gpg --batch --with-colons --list-secret-keys 2>/dev/null | awk -F: '$1 == "fpr" { print $10; exit }')
    fi
    [ -n "$keys" ] || fail 'local keychain has no private key'
    pass init "$keys" >/dev/null 2>&1 || fail 'could not initialize pass'
fi
key=$(cat "$PASSWORD_STORE_DIR/.gpg-id")
gpg --batch --list-secret-keys "$key" >/dev/null 2>&1 || fail 'local keychain private key is missing'
# Check private-key availability without writing a credential or printing data.
probe=$(printf 'keychain-check' | gpg --batch --trust-model always --encrypt --recipient "$key" 2>/dev/null \
    | gpg --batch --pinentry-mode loopback --passphrase '' --decrypt 2>/dev/null) \
    || fail 'local keychain cannot decrypt unattended'
[ "$probe" = keychain-check ] || fail 'local keychain check failed'

case "${1:-}" in
    --check-keychain) echo 'Bridge keychain ready' ;;
    --export-cert)
        [ -f "$HOME/export/cert.pem" ] || fail "use cert export in the Bridge CLI and choose $HOME/export first"
        openssl x509 -in "$HOME/export/cert.pem" -outform PEM ;;
    --dashboard) exec python3 -B /opt/proton-dashboard/helper.py ;;
    --cli) exec "$binary" --cli --log-level panic ;;
    '')
        # Invoke the packaged binary directly, never a downloaded launcher update.
        # Bridge's interactive output can contain account metadata; daemon output
        # stays private. Exit status remains visible to Docker's restart policy.
        exec "$binary" --noninteractive --log-level panic >/dev/null 2>&1 ;;
esac
