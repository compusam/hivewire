#!/usr/bin/env bash
# Authorizes a public key ONLY to tunnel to the hub.
# Usage: sudo bash add-key.sh "ssh-ed25519 AAAA... comment"
set -euo pipefail
KEY=${1:?public key}
case "$KEY" in ssh-ed25519\ *|ecdsa-sha2-*|ssh-rsa\ *) ;; *) echo "that does not look like a public key"; exit 1;; esac
case "$KEY" in *$'\n'*|*\"*) echo "invalid characters in key"; exit 1;; esac
LINE="restrict,port-forwarding,permitopen=\"127.0.0.1:7700\",command=\"/bin/false\" $KEY"
grep -qF "$KEY" /home/hivewire/.ssh/authorized_keys || echo "$LINE" >> /home/hivewire/.ssh/authorized_keys
echo "key authorized (tunnel to 127.0.0.1:7700 only)"
