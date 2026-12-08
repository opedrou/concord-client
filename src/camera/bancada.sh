#!/bin/bash
# Publica a câmera sintética em `spike-cliente` e confere no Chrome que a faixa chega e some.
# Não abre câmera nem áudio de verdade. Precisa do `npm run dev` do site. Uso, da raiz do
# cliente, com as variáveis de caminho das outras bancadas (CONCORD_SITE e CONCORD_BANCADA):
#   CONCORD_URL=http://localhost:3000 OUT=/pasta/temporaria src/camera/bancada.sh [--release]
SITE="${CONCORD_SITE:?pasta do app do site}"
: "${CONCORD_BANCADA:?pasta da bancada web}" "${OUT:?pasta temporária}" "${CONCORD_URL:?endereço do site}"
export LIBCLANG_PATH=${LIBCLANG_PATH:-/usr/lib/llvm-21/lib}
export CONCORD_ROOM=spike-cliente RUST_LOG=error CONCORD_BANCADA OUT CONCORD_URL
export CONCORD_USER="$(grep -E '^ADMIN_USERNAME=' "$SITE/.env.local" | cut -d= -f2-)"
export CONCORD_PASS="$(grep -E '^ADMIN_PASSWORD=' "$SITE/.env.local" | cut -d= -f2-)"
exec nice -n 19 cargo test "$@" bancada_camera_propria -- --ignored --nocapture
