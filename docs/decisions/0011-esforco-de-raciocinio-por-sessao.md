# ADR 0011 — esforço de raciocínio por sessão, e o mapeamento por provider

## Contexto

Antes desta decisão não existia botão de esforço: `ChatRequest` carregava
model, mensagens, tools e `max_tokens`
(`crates/tupi-kernel/src/provider.rs:10-20`), e o único jeito de raciocinar mais
ou menos era **escolher outro modelo**. No Antigravity o tier vinha embutido no
nome (`-low`, `-medium`, `-high`, `-xhigh`, `-thinking`), resolvido em
`resolve_thinking_tier` (`crates/tupi-providers/src/antigravity_thinking.rs:41-59`);
no DeepSeek e no OpenAI plano não havia campo nenhum, então a sessão não
conseguia gastar menos raciocínio num turno trivial nem mais num turno difícil.

Os três backends falam dialetos diferentes para a mesma ideia: `thinkingConfig.
thinkingBudget` (Antigravity), `reasoning_effort` (DeepSeek, compatível OpenAI) e
`reasoning.effort` (Responses API do plano). Qualquer solução que ignorasse essa
diferença mandaria campo inventado a pelo menos um deles.

## Decisão

1. **Uma escada só, `auto|off|low|medium|high|xhigh`**, com `auto` como padrão e
   aliases aceitos na entrada (`THINKING_MODES`, `ThinkingMode::parse`,
   `crates/tupi-domain/src/thinking.rs:17-76`). A escada é do domínio, não de
   cada provider: a TUI, o comando e o `ChatRequest` falam a mesma língua.
2. **O nível viaja no request como `Option`, com builder**:
   `ChatRequest.thinking: Option<ThinkingMode>`, onde `None` é exatamente
   `auto`; `with_thinking` dobra `Auto` em `None`
   (`crates/tupi-kernel/src/provider.rs:16-49`). `ChatRequest::new` continua
   válido em todo chamador — nenhum deles precisou mudar, e provider que ignora o
   campo continua correto.
3. **`auto` é omitir.** Nenhum body muda: o tier do nome do modelo continua
   mandando no Antigravity e os outros dois ficam sem o campo. `off` **desliga de
   fato** onde isso existe — Antigravity deixa de emitir `thinkingConfig`
   (`resolve_thinking_budget`,
   `crates/tupi-providers/src/antigravity_thinking.rs:70-83`) — e cai no menor
   nível aceito onde desligar não existe.
4. **Cada provider emite só o próprio campo**, nada de campo universal:

   | nível | Antigravity (`thinkingConfig.thinkingBudget`) | DeepSeek (`reasoning_effort`) | OpenAI plano (`reasoning.effort`) |
   |---|---|---|---|
   | `auto` | tier do nome do modelo; sem tier, campo fora | campo fora | campo fora |
   | `off` | `thinkingConfig` fora | `minimal` | `minimal` |
   | `low` | 1024 | `low` | `low` |
   | `medium` | 8192 | `medium` | `medium` |
   | `high` | 24576 | `high` | `high` |
   | `xhigh` | 32768 | `xhigh` | `xhigh` |

   Os budgets são os do Antigravity
   (`crates/tupi-providers/src/antigravity_thinking.rs:10-13`); o mapeamento
   DeepSeek está em `crates/tupi-providers/src/deepseek.rs:320-346` e o da
   Responses API em `crates/tupi-providers/src/openai_plan.rs:1029-1053`. Esforço
   explícito vence o tier do nome, inclusive para baixo: `low` num modelo
   `-high` pede 1024, não 24576.
5. **Três camadas, nesta ordem**: `configs/thinking.ron` é o padrão do
   repositório (arquivo opcional, `serde(default, deny_unknown_fields)`, ausência
   ou erro viram aviso no log e caem em `auto` — `crates/tupi/src/thinking.rs`);
   a escolha de sessão é gravada no redb sob `thinking_mode` com `save_setting` e
   sobrevive ao restart (`crates/tupi-app/src/thinking.rs:12-23`); `auto` é o
   último recurso.
6. **A troca vale a partir do próximo passo do turno.** O nível é lido do atômico
   dentro do laço de passos (`crates/tupi-app/src/app.rs:1438`), não capturado
   antes do spawn.
7. **Interface**: `/effort [nível]` e `ctrl+t` (cicla a escada). Sem argumento, o
   comando mostra o nível atual e a lista aceita, gastando zero token; o atalho
   só entra com `is_shortcut_char`, que descarta AltGr
   (`crates/tupi-tui/src/run.rs:821-846`). O contrato de uso completo está em
   [`features/thinking-mode.md`](../features/thinking-mode.md).

## Alternativas rejeitadas

- **Deixar só o tier no nome do modelo (o status quo).** É a alternativa
  central recusada: obriga a trocar de cérebro para mudar de esforço, o que
  descarta o histórico da conversa, muda o modelo selecionado persistido e faz o
  turno seguinte pagar prompt novo. Pior: o tier não existe para DeepSeek nem
  para o OpenAI plano (a sessão ficaria sem alavanca nenhuma), e nome de modelo
  sem marcador não tem tier — `auto` nesses casos já é "sem campo". O nome
  continua valendo como *default* (`auto`), não como única porta.
- **Campo universal `thinking` no body de todos os providers.** Campo que o
  backend não conhece é recusado com 400 ou ignorado em silêncio; nos dois casos
  a telemetria passaria a mentir sobre o esforço pedido.
- **Expor o orçamento em tokens na interface** (1024/8192/…). Nos providers de
  `reasoning_effort` a unidade não existe: o mesmo número significaria coisas
  diferentes por backend, e o usuário teria que saber qual provedor está ativo.
- **`off` como "omitir o campo" em todo lugar.** Omitir não desliga nada onde o
  padrão do backend já é raciocinar: `off` seria um rótulo sem efeito.
- **Capturar o nível no início do turno.** Quem percebe o custo é o passo 2, não
  o usuário antes de enviar; congelar no início obrigaria a reiniciar o turno
  justamente para desligar o raciocínio que está caro.
- **`configs/thinking.ron` como botão ao vivo.** Arquivo do repositório é padrão
  versionado, não estado de sessão: editá-lo no meio do turno criaria estado
  global mutável e divergência entre máquinas.

## Consequências

- **Piso do Claude.** O orçamento de thinking sai do mesmo `maxOutputTokens`,
  então o piso `CLAUDE_THINKING_MAX_OUTPUT_TOKENS = 64_000`
  (`crates/tupi-providers/src/antigravity_thinking.rs:91`) vale para qualquer
  nível explícito, mesmo quando o chamador pede `max_tokens` menor
  (`crates/tupi-providers/src/antigravity.rs:478-485`). Em modelo Claude o teto
  de saída não desce junto com `off`: o excedente não é consumido (a geração para
  no stop token), mas o teto declarado é 64k e teto não é gasto.
- **Custo.** Subir de nível aumenta tokens de raciocínio, cobrados como saída em
  mais de um backend; `xhigh` no Antigravity reserva 32.768 tokens de
  raciocínio por passo. `auto` mantém exatamente o custo anterior à decisão — é
  por isso que ele é o padrão e nenhum body mudou com a escada.
- **DeepSeek com tools.** Em thinking mode o provedor exige `reasoning_content`
  de volta em todo turno do assistente, inclusive vazio
  (`crates/tupi-providers/src/deepseek.rs:256-299`). `off` mexe em
  `reasoning_effort`, não nesse reenvio: remover o `reasoning_content` quando há
  tools no request vira 400.
- **Depuração honesta — lacuna aberta.** O nível chega ao `ChatRequest` de cada
  passo (`with_thinking`, `crates/tupi-app/src/app.rs:1435-1446`), mas o cabeçalho
  de `crate::debug::render_prompt` imprime só modelo e quantidade de tools
  (`crates/tupi-app/src/debug.rs:19-21`): o esforço **não** aparece no prompt
  renderizado nem no corpo de telemetria. Até isso ser corrigido, quem quiser
  provar o que foi enviado precisa ler o body do provider — o relatório de debug
  sozinho mente por omissão.
- **Revisar quando** a telemetria mostrar que `auto` deixa turnos triviais caros
  (aí o padrão do `configs/thinking.ron` muda, não a escada), ou quando um
  provedor de `reasoning_effort` aceitar "desligado" de verdade — nesse dia `off`
  deixa de ser `minimal`.
