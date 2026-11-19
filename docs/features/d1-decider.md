# Modelo de decisão `d1` — residente no `mistral.rs`

O `d1` (LiquidAI `d1-2B`) é o modelo local de decisão: responde em **um único
forward pass** (`noul`, `choice`, `score`), sem gerar tokens. Ele não é
`Generator` nem `Embedder`; o contrato é `tupi_kernel::decide::Decider`
(`crates/tupi-kernel/src/decide.rs:99`), e **nenhum fluxo o consome ainda** —
esta entrega deixa o modelo pronto, não plugado.

## Como entra

- `crates/tupi-providers/src/decider.rs` (feature `local-mistral`) implementa
  `Decider` sobre `send_decision_request` do `mistral.rs`. A recarga do motor
  fica numa thread própria (`tupi-d1`), então o `decide()` síncrono funciona de
  qualquer contexto.
- O slot é de processo: `tupi_providers::decider::slot()` devolve o
  `DeciderSlot`; `slot().get()` é `None` até a carga terminar.
- No boot, `crates/tupi/src/main.rs` dispara `decider::warm` em background
  somente com `local-mistral` e `TUPI_D1=on` (ou `1`/`true`). O boot não
  espera: o slot passa de vazio a pronto, e falha de download/carga só gera
  `warn`.
- O padrão é não aquecer: sem consumidor, o d1 não ocupa ~1,3 GB residentes.
  `TUPI_D1=off` (ou `0`/`false`) mantém o comportamento desligado;
  `crates/tupi/src/config.rs` (`decider_enabled`) é o gate.

## Artefatos

O loader do `mistral.rs` exige o projector junto dos pesos
(`crates/tupi-infer/src/download.rs`); o SHA-256 e o tamanho dos dois são
conferidos antes de abrir.

| Campo | Pesos | Projector |
|---|---|---|
| Repositório | `LiquidAI/d1-2B-GGUF` | `LiquidAI/d1-2B-GGUF` |
| Arquivo | `d1-2B-Q4_K_M.gguf` | `mmproj-d1-2B-Q8_0.gguf` |
| Tamanho | 1.099.629.888 bytes | 203.031.584 bytes |
| SHA-256 | `adca5789ad30ae6027e8e936749bb9f19673097492ab26fa1c5b69643ca50b4b` | `62cc6d74fd1e5b1d6b48518566bf4c0cfd2468079a0c096ea323b74eed01e0d1` |

Destino: `~/.tupi/models/LiquidAI/d1-2B-GGUF/`. O download grava `.part`,
confere tamanho e SHA-256 e só então renomeia; arquivo presente com hash
divergente é apagado e baixado de novo.

## Mapeamento

| Contrato | `mistral.rs` | volta |
|---|---|---|
| `Noul { prompt }` | `DecisionQuestion::Noul` | `value = noul >= 0.5`, confiança = `max(noul, 1-noul)` |
| `Choice { prompt, options }` | `DecisionQuestion::Choice`, `multiple = false` | id vencedor + confiança; sem escolha na resposta vira `Unsupported` |
| `Score { prompt, levels }` | `DecisionQuestion::Score` | nível = argmax das probabilidades, confiança = maior |

Estado chega como texto (`DecisionRequest::new(Value::String(state))`).
`choice` sem opções e `score` com menos de dois níveis são recusados antes de
chamar o modelo.

## Custo e limites

- **Memória**: ~1,3 GB residentes (1,02 GiB de pesos + 194 MiB de projector)
  enquanto a sessão durar, mesmo sem consulta.
- **Rede**: ~1,3 GB no primeiro boot que aquecer o d1; depois só a leitura para
  conferir o hash.
- **Janela**: `max_model_len = 8192` (`CONTEXT_TOKENS`); a questão inteira
  precisa caber num batch — acima disso a carga/consulta falha, não trunca.
- **Sem consumidor e sem roteamento**: nenhuma tool, prompt ou modo consulta o
  d1; a escolha de modelo em `/models` continua manual e o d1 não aparece lá
  (não é modelo de conversa).
- **Qualidade**: 2B Q4 em CPU não substitui o modelo remoto; a decisão é
  calibrada pelo modelo, não medida contra gabarito neste repositório.

## Prova de prontidão

`crates/tupi-providers` tem um teste `#[ignore]` que carrega o d1 do cache e
responde uma questão de cada tipo:

```bash
cargo test -p tupi-providers --features local-mistral d1_answers_real_questions -- --ignored --nocapture
```

Sem os dois GGUF no cache, o teste avisa e passa sem carregar — a suíte nunca
baixa o modelo. A execução real de referência (2026-11-18) baixou os dois
arquivos, conferiu os SHA-256 acima, carregou o motor e devolveu as três
respostas com confiança em `0.0..=1.0`.
