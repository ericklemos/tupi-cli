#!/usr/bin/env bash
# Build principal do tupi: release + GPU CUDA = "todo o poder da ferramenta".
#
#   scripts/build-default.sh                       # build completo
#   scripts/build-default.sh --locked              # argumentos extras vão para o cargo
#   TUPI_FEATURES=metal scripts/build-default.sh   # mesmo build, outro backend de GPU
#
# Por que `--features cuda` é o build cheio (`crates/tupi/Cargo.toml:57`):
#
#   cuda = ["local-models", "local-mistral", "tupi-infer/cuda",
#           "tupi-providers/local-mistral-cuda"]
#
# Isto é: embedder + gerador de resumos (llama.cpp), o provedor local
# (mistral.rs) e o backend de GPU nos dois. O default (`local-models` +
# `local-mistral`) é o build leve de CPU — `cargo build` sozinho não tem GPU.
#
# O que deliberadamente NÃO entra neste comando:
#
# - `mimalloc`: opt-in só para o A/B de alocador (`docs/perf/allocator-and-linker.md`);
#   medido sem ganho e nunca no build padrão.
# - `target-cpu=native` e linker rápido: ficam em `~/.cargo/config.toml` local,
#   nunca no repositório (`docs/perf/baseline.md`, "Opt-in local").
#
# Requisitos: toolkit CUDA (`nvcc`; `.cargo/config.toml` já fixa `CUDACXX` com
# `force = false`) e paciência — `llama.cpp` em CUDA, somado a
# `codegen-units = 1` + ThinLTO do `[profile.release]`, faz deste o build mais
# caro do repositório. A seleção é `-p tupi` porque a raiz é workspace virtual
# (sem `[package]`): a feature é do pacote do binário, não do workspace.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"

FEATURES=${TUPI_FEATURES:-cuda}
BIN="$ROOT/target/release/tupi"

echo "+ cargo build --release -p tupi --features $FEATURES $*"
cargo build --release -p tupi --features "$FEATURES" "$@"

if [[ ! -x $BIN ]]; then
    echo "erro: $BIN não foi gerado" >&2
    exit 1
fi

size=$(wc -c < "$BIN" | tr -d ' ')
echo "ok: $BIN ($size bytes)"

# Sanidade do backend. `strip = "symbols"` apaga os símbolos, então a checagem é
# por string e só avisa: binário sem CUDA continua válido (o carregador do
# llama.cpp loga o fallback para CPU).
if [[ $FEATURES == *cuda* ]] && command -v strings >/dev/null 2>&1; then
    if ! strings "$BIN" | grep -qi 'ggml_backend_cuda\|cudart'; then
        echo "aviso: nenhuma string de CUDA no binário; confira se o toolkit entrou (CUDACXX)" >&2
    fi
fi
