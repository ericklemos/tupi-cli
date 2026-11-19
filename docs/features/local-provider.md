# Provedor local LFM

O `/models` lista `local/lfm3` e as famílias menores (por exemplo,
`local/lfm2.5-q4`). A geração local roda no `mistral.rs` dentro do processo.
Só o embedding fica no `llama-cpp-2`.

**Gatilho:** ao mexer em seleção de modelo, no provedor `local` ou nas features
de IA local do binário.

## Como entra

- `crates/tupi-providers/src/local.rs` implementa `Provider` com `id` `local`.
  `list_models` não carrega pesos.
- A primeira demanda de `local/lfm3` escolhe o maior quant que cabe na memória
  disponível, até Q8. Chat, `delegate`, `delegate_batch` e resumos compartilham
  a mesma carga e a mesma instância até o processo sair. Um erro de carga é
  compartilhado também, sem fallback para outro modelo.
- IDs legados salvos como `lfm3-q8` migram para `lfm3`; sufixos legados aceitos
  não forçam outro quant. Para as outras famílias o catálogo ainda indica o
  quant. Subagentes não carregam pesos por caminho GGUF; use `local/lfm3` ou
  configure explicitamente outro `provedor/modelo`.
- O registro acontece em `crates/tupi/src/main.rs`, depois dos provedores
  remotos; a seleção salva no redb vale na próxima subida.
- `TUPI_PROVIDER=local` (ou uma seleção salva do provedor `local`) inicia sem
  `DEEPSEEK_API_KEY`.
- A feature `local-mistral` (`crates/tupi/Cargo.toml`) vem no `default` e existe
  só para o build leve continuar possível com `--no-default-features`.
  `--features cuda`/`metal` liga o backend de GPU equivalente.

## Famílias e escada

Três famílias, do maior para o menor. Cada degrau desconta espaço para pesos,
contexto e execução. Q8 é o teto para todas as famílias. O BF16 não pode ser
selecionado; uma seleção antiga salva migra no boot para `lfm3` ou, nas
outras famílias, para o Q8 da mesma família. Os arquivos em cache são mantidos.

| Família | GPU | CPU |
| --- | --- | --- |
| `lfm3` (1.7B) | ≥4,5 GiB Q8 · ≥4 Q6 · ≥3,5 Q5 · ≥3 Q4 | ≥8 GiB Q8 · ≥6 Q6 · ≥4 Q5 · ≥3 Q4 |
| `lfm2.5` (1.2B Instruct) | ≥1,6 GiB Q8 · ≥0,9 Q4 | ≥2 GiB Q8 · ≥0,9 Q4 |
| `lfm2.5-mini` (350M) | ≥0,6 GiB Q8 · ≥0,4 Q4 | ≥0,5 GiB Q8 · ≥0,3 Q4 |

Sem memória legível ou abaixo do menor degrau, a família não aparece no
catálogo; se nada couber, o `/models` não mostra opção local.

A memória consultada é a VRAM livre (`nvidia-smi`) quando o build tem `cuda`;
nos demais casos, `MemAvailable` do sistema. Fonte:
`crates/tupi-providers/src/local.rs` (`Family::ladder`, `Family::choose`,
`available_memory`).

## Artefatos

| Família | Arquivo | Bytes |
| --- | --- | --- |
| `lfm3` | `LFM3-1.7B-Q8_0.gguf` / `-Q6_K` / `-Q5_K_M` / `-Q4_K_M` | 1,85 GB → 1,10 GB |
| `lfm2.5` | `LFM2.5-1.2B-Instruct-Q8_0` / `-Q4_K_M` | 1,25 GB → 0,73 GB |
| `lfm2.5-mini` | `LFM2.5-350M-Q8_0` / `-Q4_K_M` | 0,38 GB → 0,23 GB |

O download sai do repositório `LiquidAI/<modelo>-GGUF`, grava `.part`, confere
tamanho e SHA-256 antes de renomear, e reusa o cache em
`~/.tupi/models/LiquidAI/…`. O primeiro consumidor paga download e carga.
O quant do LFM3 fica fixo pelo restante da execução.

O turno vê o que está acontecendo: o provedor emite avisos
(`ProviderEvent::Notice` → `Event::Notice`) com o início do download, o
progresso a cada 5% (`baixando LFM3-1.7B-Q8_0.gguf: 45% (850 MB de 1846 MB)`) e
`carregando …` antes do primeiro token.

## Ferramentas e raciocínio

- As chamadas do assistente são renderizadas em `<tool_call><function=…>` com
  `<parameter=…>`, porque o template recusa argumentos como string JSON. A
  execução continua no loop de ferramentas do Tupi, não no motor.
- `ThinkingMode::Auto` não envia campo (vale o padrão do template); `Off` envia
  `enable_thinking: false`; os demais níveis ligam o raciocínio.

## Limites

- A janela declarada ao motor é `8192` tokens (`CONTEXT_TOKENS`) por padrão;
  `TUPI_LOCAL_CONTEXT=<tokens>` testa outro tamanho sem recompilar. Na RTX 5060
  de 8 GiB com Q8, 20.000 tokens foram validados e 24.000 falharam no KV cache.
  No CUDA,
  o chat pede explicitamente KV para uma sequência de 8192 tokens, em vez de
  deixar a capacidade no automático. O Tupi limita a saída a 1024 tokens
  (ou ao limite configurado, se menor) e desconta essa reserva do orçamento
  de entrada; o teto inclui o histórico e as ferramentas.
- Não há roteamento automático entre local e API; a escolha é sempre do usuário
  via `/models`.
- **Ferramentas nos modelos pequenos não foram validadas.** O template do LFM3
  tem `<tool_call>`; o suporte do 1.2B e do 350M e a confiabilidade deles em uso
  agêntico ainda não foram medidos. Trate-os como conversa até haver teste.
- Qualidade e velocidade não equivalem às dos modelos remotos; nada aqui promete
  paridade medida.
