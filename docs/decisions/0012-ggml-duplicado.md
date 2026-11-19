# ADR 0012: ggml duplicado (whisper × llama) — transcrição removida

## Contexto

`tupi` com `--features cuda` liga `local-models` e `transcribe` no mesmo binário
(`crates/tupi/Cargo.toml:57`). Cada lado traz **sua própria cópia estática do
ggml**:

| Crate | Motor | ggml |
|---|---|---|
| `whisper-rs-sys` 0.15.0 (via `whisper-rs` 0.16) | whisper.cpp | **0.9.5** |
| `llama-cpp-sys-2` 0.1.161 (via `llama-cpp-2`) | llama.cpp | **0.26.0** |

Ambos linkam ggml estático (`whisper-rs-sys/build.rs:312-315`, com
`BUILD_SHARED_LIBS=OFF` em `:185`; `llama-cpp-sys-2` idem) e o rustc empacota as
libs nativas no rlib: `ar t` lista `ggml.c.o` e `ggml-backend.cpp.o` em
**`libwhisper_rs_sys-*.rlib` e `libllama_cpp_sys_2-*.rlib`**. No link final os
dois conjuntos entram e centenas de símbolos `ggml_*` ficam definidos duas
vezes.

Medido: `mold`, `ld.lld` e `ld.bfd` recusam o link. Não é o linker da máquina.

O build padrão (`local-models` + `local-mistral`, sem `transcribe`) não sofre:
é o `cuda`/`scripts/build-default.sh` que combina os dois.

## Tentativa: `--allow-multiple-definition` (descartada)

Emitimos `cargo:rustc-link-arg=-Wl,--allow-multiple-definition` no `build.rs`
do binário (Linux/FreeBSD). O link passou e o smoke inicial parecia bom —
`tupi transcribe` rodou o whisper em CUDA (`0.26s`) e o embedder embedou 25
arquivos com `0 erros`.

Mas o binário **aborta no boot**, ao carregar/usar o modelo local:

```text
llama-cpp-sys-2-0.1.161/llama.cpp/ggml/src/ggml.c:5573:
GGML_ASSERT(a->op == GGML_OP_FLASH_ATTN_EXT) failed
```

SIGABRT (exit 134). A/B medido na mesma máquina:

| Binário | `tupi --web` (60 s) |
|---|---|
| com `transcribe` + flag | SIGABRT em `GGML_ASSERT` |
| sem `transcribe` (só `local-models`) | sobe e roda, sem assert |

É o previsto: a primeira definição vence, o ggml 0.26 do llama passa a chamar
implementações do 0.9.5 do whisper, e a estrutura/vtable não bate. A flag foi
removida; o ADR fica como registro negativo.

## Decisão

**Remover a transcrição do produto**: saem `crates/tupi-transcribe`, o
subcomando `tupi transcribe`, a feature `transcribe` e a dependência
`whisper-rs` (com ela, o ggml 0.9.5). O ASR não foi portado para o `sherpa-rs`.

O `archive` não perde a capacidade: ele nunca teve um `Transcriber` injetado
(`crates/tupi-tools/src/tools/archive/mod.rs:129`) e continua podendo transcrever
por um `whisper-cli` externo via `CommandTranscriber`
(`crates/tupi-tools/src/archive/derive.rs:108`), fora do binário.

## Alternativas consideradas (não tomadas)

1. **ASR pelo `sherpa-rs`** (já usado na diarização, `download-binaries`, ONNX
   sem ggml). Elimina o ggml 0.9.5; custa trocar os artefatos de
   `ggerganov/whisper.cpp` (GGML) por ONNX e revisar `asr.rs`/`model.rs`.
2. **Embedder/gerador no `mistral.rs`** (candle, já no binário). Elimina o
   `llama-cpp-sys-2` e alinha com a decisão do d1, mas é migração grande — e o
   d1 manteve a remoção do caminho llama.cpp do `tupi-infer` fora de escopo
   (`docs/superpowers/specs/2026-11-18-d1-mistral-resident-design.md:27`).
3. **Binário `tupi-asr` separado**: mantém as duas ABIs nativas e os modelos
   atuais; `tupi transcribe` executa o binário irmão. Custa um processo próprio
   (contra "sem processo externo") e um segundo artefato no release.
4. **Fork do `whisper-rs-sys`** renomeando os símbolos `ggml_*`
   (`objcopy`/`-D`): preserva as duas ABIs, custa vendorizar ~14 MB e regerar a
   lista a cada bump do crate.

## Consequências

- `--features cuda` volta a linkar: sobra só o ggml do `llama-cpp-2` (0.26.0).
- O binário perde `tupi transcribe`, os modelos GGML de ASR e o requisito de
  `ffmpeg` para transcrever; README e docs deixam de prometer o subcomando.
- `scripts/build-default.sh` volta a descrever o que realmente compila.
- macOS/Windows ficam sem o conflito pelo mesmo motivo — não há flag a portar.
- Se a transcrição voltar, ela precisa de um motor sem ggml (sherpa/ONNX) ou de
  um processo próprio; o conflito descrito aqui volta com qualquer `whisper-rs`.
