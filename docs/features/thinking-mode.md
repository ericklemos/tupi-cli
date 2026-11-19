# Esforço de raciocínio — `/effort <nível>` e `ctrl+t`

O esforço (thinking mode) é escolhido na sessão, não no nome do modelo. A
decisão e o mapeamento por provider estão na
[ADR 0011](../decisions/0011-esforco-de-raciocinio-por-sessao.md); este documento
é o contrato de uso: o que a interface oferece, onde cada peça mora e o que os
testes travam.

## A escada

Uma só, do domínio: `auto|off|low|medium|high|xhigh`
(`THINKING_MODES`, `ThinkingMode::parse`, `ThinkingMode::canonical_list`,
`crates/tupi-domain/src/thinking.rs:17-91`). Aliases de entrada caem no mesmo
degrau; valor desconhecido é recusado. `auto` é o padrão e significa **não
mandar campo nenhum** — exatamente o comportamento anterior à opção existir.
`Display` devolve o nome canônico, que é o rótulo do rodapé e da lista de ajuda.

## Interface

- **`/effort <nível>`** — resolvido antes da cadeia de comandos de `/`, só com a
  sessão ociosa (`crates/tupi-tui/src/run.rs:335-374`). Com argumento, delega
  `Command::SetThinking` ao app e deixa o aviso
  `esforço: <nível> — vale no próximo passo do turno`; valor fora da escada cai
  no mesmo caminho de `/effort` sem argumento.
- **`/effort` sem argumento não é erro** e não gasta token: mostra o nível atual
  e a escada aceita (`effort_usage`, `crates/tupi-tui/src/state.rs:20-26`).
- **`ctrl+t`** cicla a escada na ordem canônica
  (`crates/tupi-tui/src/run.rs:139-155`). A tecla é consumida — nunca vira
  texto — e funciona com o turno rodando, porque quem decide o próximo passo é o
  laço de passos, não o começo do turno. O ciclo é `(índice + 1) % 6` no app
  (`crates/tupi-app/src/app.rs:2393-2397`).
- **Rodapé.** O esforço fica ao lado do modelo, provider e status
  (`crates/tupi-tui/src/run.rs:1472-1512`): `auto` sai em cinza escuro, nível
  explícito em ciano. Em tela estreita ele é o **primeiro** a sair — `auto` não
  muda body, então escondê-lo não esconde comportamento.
- **Autocomplete.** `/effort` entra em `COMMANDS` e a lista de degraus completa o
  argumento (`crates/tupi-tui/src/state.rs:8-14` e `:651-660`).

## Três camadas, nesta ordem

1. **redb** — a escolha de sessão vai para `save_setting` sob a chave
   `thinking_mode` e sobrevive ao restart
   (`crates/tupi-app/src/thinking.rs:12-23`). Pares ausente, vazio ou
   desconhecido caem em `auto`.
2. **`configs/thinking.ron`** — padrão do repositório (`effort: "auto"`), lido
   por `crates/tupi/src/thinking.rs` com `serde(default, deny_unknown_fields)`;
   arquivo ausente ou inválido vira aviso no log e cai em `auto`. Entra no app
   por `App::with_thinking` e não sobrescreve o que já está no redb
   (`crates/tupi-app/src/app.rs:635-643`).
3. **`auto`** — último recurso.

`App::set_thinking` grava no redb **antes** de trocar o atômico: o nível exibido
é sempre o que sobrevive ao restart. Falha de gravação é erro, não troca silenciosa
(`crates/tupi-app/src/app.rs:645-666`).

## Do atômico ao body

O nível vive num atômico lido **dentro** do laço de passos
(`crates/tupi-app/src/app.rs:1435-1446`), então a troca vale do próximo request
em diante e não corrompe o passo em andamento. O request sai com
`with_thinking(...)`, que dobra `Auto` em `None`
(`crates/tupi-kernel/src/provider.rs`).

| nível | Antigravity (`thinkingConfig.thinkingBudget`) | DeepSeek (`reasoning_effort`) | OpenAI plano (`reasoning.effort`) |
|---|---|---|---|
| `auto` | tier do nome do modelo; sem tier, campo fora | campo fora | campo fora |
| `off` | `thinkingConfig` fora | `minimal` | `minimal` |
| `low` | 1024 | `low` | `low` |
| `medium` | 8192 | `medium` | `medium` |
| `high` | 24576 | `high` | `high` |
| `xhigh` | 32768 | `xhigh` | `xhigh` |

- Antigravity: `resolve_thinking_budget` junta esforço e tier do nome
  (`crates/tupi-providers/src/antigravity_thinking.rs:70-83`); budgets em
  `:10-13`. Esforço explícito vence o nome, inclusive para baixo. Em Claude o
  piso `CLAUDE_THINKING_MAX_OUTPUT_TOKENS = 64_000` (`:91`) vale para qualquer
  nível, porque o orçamento de thinking sai do mesmo `maxOutputTokens`.
- DeepSeek: `reasoning_effort` dentro de `build_body`
  (`crates/tupi-providers/src/deepseek.rs:256-346`). `off` mexe só nesse campo —
  o reenvio de `reasoning_content` dos turnos do assistente continua obrigatório
  quando há tools no request; removê-lo vira 400.
- OpenAI plano: `reasoning.effort` na Responses API; sem esforço o campo não
  existe.

## Invariantes

- `auto` não muda nenhum body: é o padrão e o custo de antes.
- Cada provider emite só o campo que aceita — nada de campo universal.
- `/effort` inválido não grava nada e devolve a lista de aceitos.
- `ctrl+t` nunca insere caractere (`is_shortcut_char` já descarta AltGr) e não
  conflita com `ctrl+o`, `ctrl+c`, `ctrl+q`.
- A troca é sempre do próximo passo; o passo em voo não é reescrito.

## Testes que travam o comportamento

- Domínio: ida e volta dos degraus, aliases no mesmo nível, valor inválido
  recusado, `auto` omitindo o campo, lista canônica igual à do comando,
  serde com o rótulo canônico (`crates/tupi-domain/src/thinking.rs:119-173`).
- Config: arquivo versionado válido, campo omitido usando o default, esforço
  explícito vencendo, valor e campo desconhecidos recusados, arquivo quebrado
  nomeando o próprio caminho, arquivo ausente caindo no default
  (`crates/tupi/src/thinking.rs:72-128`).
- App: ida e volta pelo atômico, código desconhecido caindo em `auto`, valor
  salvo voltando como o mesmo nível, ausência ou lixo caindo em `auto`
  (`crates/tupi-app/src/thinking.rs:38-68`).
- TUI: `draw_details_shows_effort_beside_model` e
  `draw_details_hides_effort_when_narrow` (`crates/tupi-tui/src/run.rs:3891-3921`).
- Providers: body com e sem esforço em cada um dos três backends.

## Limitações conhecidas

- **O prompt renderizado não mostra o esforço.** `crate::debug::render_prompt`
  imprime modelo e quantidade de tools no cabeçalho
  (`crates/tupi-app/src/debug.rs:19-21`); o nível não aparece ali nem no corpo de
  telemetria. Até isso ser corrigido, o relatório de debug não prova o esforço
  enviado — o que prova é o body do provider.
- **`ctrl+t` não é anunciado no rodapé de atalhos** (`crates/tupi-tui/src/run.rs:1520-1524`):
  só `/effort` aparece na lista, então o atalho é descobrível apenas por
  documentação.
- **`/effort` textual exige sessão ociosa**; trocar no meio do turno é só pelo
  `ctrl+t`.
- **`off` não desliga de fato** nos backends de `reasoning_effort`: vira
  `minimal`, o menor nível que eles aceitam.
