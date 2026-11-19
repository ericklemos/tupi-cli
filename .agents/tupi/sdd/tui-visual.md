<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# TUI: paleta semântica, contraste e hierarquia visual (`tui-visual`)

**Status:** failed

## Objetivo

Melhorar legibilidade, contraste e hierarquia visual do TUI (`crates/tupi-tui`) sobre um único tema — fundo escuro, o padrão do terminal —, sem dependência nova e sem mudar contrato de transcript/eventos. Entregar uma paleta semântica num ponto só (com degradação em `NO_COLOR`), tirar os textos secundários do limite de contraste, dar noção de progresso no rodapé (barra de contexto e tempo de estado), separar turnos e contornar o bloco de tool aberto no transcript, unificar a linguagem de "estou trabalhando" (spinner) e alinhar modal/sugestões ao padrão de seleção já usado no app.

## Restrições

- Tema único: uma paleta só, decidida para fundo escuro. Nenhum seletor de tema, nenhuma detecção de fundo claro e nenhuma variável de configuração nova.
- Não mudar backend, eventos, medição de tempo nem provider: o render só formata o que chega (`docs/architecture.md:32-36`).
- Texto novo no transcript nasce em `transcript_layout_expanded` como `Line` + `owners.push(...)`; row desenhada fora quebra o hit-test de seleção e a cópia por arraste (`docs/conventions.md:12-16`).
- Sem dependência nova (nem de UI nem de config): `configs/` não tem hoje nenhuma chave de TUI/tema (busca nesta sessão sem casamento).
- Só glifos de largura 1 (`crates/tupi-tui/src/run.rs:1853-1854`).
- Dashboard web fora de escopo, de propósito (`docs/features/tui-tool-usage.md:112-113`).
- Não-objetivo: syntax highlight, numeração de linha e markdown no detalhe da tool (`docs/features/tui-tool-detail-inline.md:146`).
- Não-objetivo: persistir argumentos/detalhe no transcript salvo (`docs/features/tui-tool-detail-inline.md:135-140`).
- Cada task de render deve caber em <=50 linhas de mudança e manter os testes de formato verdes (`docs/features/tui-tool-usage.md:95-108`).
- Degradação por largura continua valendo: título do composer some, placar cai antes do contexto, esforço some se não couber (`crates/tupi-tui/src/run.rs:1274-1290`, `1559-1597`).

## Nuances

- São 90 pinturas de cor literais em `crates/tupi-tui` e nenhum tratamento de `NO_COLOR`/`COLORTERM`/`Color::Rgb` (busca nesta sessão): a hierarquia inteira é glifo + cor.
- `heading_marker` devolve `""` (`crates/tupi-tui/src/markdown.rs:51-53`), então sem cor H1 e H4 ficam idênticos.
- `CODE_BACKGROUND: Color::Indexed(236)` / `CODE_FOREGROUND: Indexed(252)` (`crates/tupi-tui/src/markdown.rs:12-13`): com tema único escuro o bloco não some, mas o par nunca foi medido — o risco é piso de contraste, não ilegibilidade.
- `DarkGray` é a cor de TODO texto secundário e fica no limite do contraste sobre fundo escuro: provider/status e atalhos do rodapé (`run.rs:1493-1524`, `1615-1617`), `ctx` (`1570`), lead e tempo da tool (`2022`, `2034`), memórias (`2071-2081`).
- `DarkGray` + `Modifier::DIM` empilhados nas memórias (`run.rs:2078-2081`) praticamente apagam o texto em fonte fina.
- Seleção de texto já usa `Modifier::REVERSED` (`crates/tupi-tui/src/selection.rs:135`), mas overlay e sugestões usam `bg(Cyan)+fg(Black)+BOLD` (`run.rs:1648-1652`, `1714-1718`): duas linguagens para o mesmo 'selecionado'.
- `state.waiting(now)` (`crates/tupi-tui/src/state.rs:398-404`) e `turn_elapsed` (`379-395`) existem mas nenhum render os consome; `status_label` mostra o status sem tempo (`run.rs:1802-1808`).
- O contexto é texto puro `tokens/budget (N%)` (`run.rs:1539-1546`) e já tem cor por limiar 75/90 (`1534-1538`): uma barra de 8 colunas cabe no mesmo `ctx_width` sem novo campo de estado.
- `placar_spans` já é a primeira coisa a cair quando a largura aperta (`run.rs:1559-1560`) — qualquer adição ao rodapé entra nessa ordem de sacrifício, não no lugar do contexto.
- Sub-chamadas de `pipeline` usam `└ ` para todos os níveis (`run.rs:1983-1990`), então irmão e último filho ficam visualmente iguais; a profundidade vem da contagem de `#` no `call_id` (`docs/features/tui-tool-usage.md:117-119`).
- Bloco de tool aberto empilha argumentos e resultado com o mesmo recuo e sem contorno (`run.rs:2044-2062`), então o detalhe encosta no texto seguinte.
- Tool em voo tem spinner braille de 8 frames (`run.rs:1866-1872`), mas o 'processando...' do turno é estático (`run.rs:2160-2165`).
- O overlay só faz `Clear` + borda, sem fundo (`run.rs:1693-1700`), e não há marcador de itens fora da tela; a linha de dicas só mostra posição quando `items > visible` (`run.rs:1682-1690`).
- Teste de revisão visual existente a preservar/atualizar: `visual_review_of_a_multi_tool_turn` (`docs/features/tui-tool-usage.md:105`).

## Tasks

- [x] **T1** Paleta semântica num ponto só (theme.rs)
  - Criar `crates/tupi-tui/src/theme.rs` com papéis semânticos (`accent`, `strong`, `muted`, `success`, `warn`, `danger`, `frame`) resolvidos uma única vez para fundo escuro, e registrar o módulo em `crates/tupi-tui/src/lib.rs`. Trocar as cores literais de `run.rs` e `markdown.rs` pelos papéis, sem mover layout. Base para `NO_COLOR`.
  - Nuance: `DarkGray` é hoje a cor de todo texto secundário (`run.rs:1493-1524`, `1570`, `1615-1617`, `2022`, `2034`, `2071-2081`): o papel `muted` precisa ficar acima do piso de contraste, não repetir DarkGray.
  - [x] **T1.1** Criar `theme.rs` com papéis semânticos e piso de contraste (sem seletor de tema) — `theme.rs` compila, está registrado em `lib.rs`, e um teste verifica que todo papel tem contraste mínimo sobre fundo escuro.
  - [x] **T1.2** Substituir as cores literais de `run.rs` e `markdown.rs` pelos papéis do `theme` — Nenhuma `Color::DarkGray`/`Color::Cyan` literal sobra nos caminhos de render de `run.rs`; os testes de formato do transcript e do rodapé seguem verdes.
  - [x] **T1.3** Degradação em `NO_COLOR`: cor vira modificador + marcador textual (com `heading_marker` deixando de ser vazio) — Com `NO_COLOR` setado, o layout sai com `BOLD`/`ITALIC`/`REVERSED` e headings ganham marcador; teste de snapshot nesse modo.
- [x] **T2** Piso de contraste do bloco de código
  - O tema é único e escuro, então o bloco não some; o que falta é medir o par e assentar o piso. Ajustar somente se ficar abaixo do piso, mantendo a moldura de `code_top`/`code_bottom`.
  - Nuance: `CODE_BACKGROUND: Indexed(236)` / `CODE_FOREGROUND: Indexed(252)` (`crates/tupi-tui/src/markdown.rs:12-13`) nunca foram medidos: o risco é piso de contraste, não ilegibilidade.
  - [x] **T2.1** Medir o par fg/bg no `TestBackend` e ajustar só se estiver abaixo do piso — `fenced_code_gets_a_language_label_and_background` trava o par final; o número medido fica registrado no corpo do teste ou no detalhe da task.
- [x] **T3** Rodapé: contraste, barra de contexto e tempo de estado
  - Tirar os textos secundários do limite de contraste via papel `muted`, acrescentar barra compacta de contexto ao lado do número e mostrar o tempo do estado atual usando `waiting`/`turn_elapsed`. Respeitar a ordem de sacrifício por largura.
  - Nuance: `waiting(now)` (`state.rs:398-404`) já existe e nenhum render o consome.
  - Nuance: O placar já cai primeiro (`run.rs:1559-1560`): a barra entra no `ctx_width` existente, o tempo entra no `left_line`.
  - [x] **T3.1** Barra compacta de contexto (8 colunas) com a cor por limiar já existente — Rodapé mostra `███░░░░░` + `45k/128k (35%)`; em largura estreita a barra cai antes do número, e o teste de largura do rodapé cobre os dois casos.
  - [x] **T3.2** Tempo do estado no rodapé (`streaming · 12s`) a partir de `waiting`/`turn_elapsed` — Estado Idle não mostra tempo; em streaming o número avança e o relógio continua nascendo no estado, nunca no render.
- [x] **T4** Transcript: régua de turno, contorno do bloco aberto e árvore de sub-chamadas
  - Separar turnos com uma régua tênue, dar borda lateral `▏` na cor do glifo ao bloco de tool aberto e desenhar `├`/`└` nas sub-chamadas de `pipeline`. Tudo como `Line` + `owners.push(...)`.
  - Nuance: Bloco aberto hoje empilha argumentos e resultado sem contorno (`run.rs:2044-2062`).
  - Nuance: `└ ` fixo em todos os níveis (`run.rs:1983-1990`); profundidade vem do `#` no `call_id`.
  - [x] **T4.1** Régua de separação entre turnos no transcript — Cada resposta nova é precedida por uma régua de largura única; `expanded_tool_block_only_adds_rows_under_its_header` continua verde.
  - [x] **T4.2** Borda lateral no bloco de tool aberto, na cor da categoria — Linhas de argumento e resultado começam com `▏` colorido; clicar em qualquer linha do bloco segue recolhendo o bloco inteiro.
  - [x] **T4.3** Árvore `├`/`└` nas sub-chamadas de `pipeline` — `subagent_tools_render_indented_under_the_agent_line` cobre irmão (`├`) e último filho (`└`).
- [ ] **T5** Uma só linguagem de 'estou trabalhando'
  - Trocar o `processando...` estático por spinner braille no mesmo passo do spinner da tool, com rótulo de fase (aguardando primeiro token vs escrevendo).
  - Nuance: Tool em voo já usa spinner de 8 frames (`run.rs:1866-1872`); `mark_first_token` (`metrics.rs`) já distingue as fases.
  - [ ] **T5.1** `processando` com spinner e fase derivada de `mark_first_token` — Enquanto o turno roda a linha anima; o frame do spinner é função de `now`, não do estado mutável, e o teste de frame determinístico cobre dois instantes.
- [ ] **T6** Modal e sugestões alinhados ao padrão de seleção
  - Overlay com fundo distinto, seleção por `REVERSED` (como `selection.rs:135`) e destaque do prefixo casado nas sugestões de comando.
  - Nuance: Overlay hoje só faz `Clear` + borda (`run.rs:1693-1700`).
  - Nuance: `bg(Cyan)+fg(Black)` (`run.rs:1648-1652`, `1714-1718`) não acompanha o tema; o app já usa `REVERSED` para seleção de texto.
  - [ ] **T6.1** Overlay com fundo e título destacado — Modal se distingue do transcript denso atrás; `overlay_shows_its_keyboard_hints_and_position` continua verde.
  - [ ] **T6.2** Seleção de overlay e sugestões por `REVERSED` — Item selecionado legível sobre fundo escuro, sem `fg(Black)` fixo.
  - [ ] **T6.3** Destacar o prefixo casado nas sugestões de comando — Digitar `/mo` destaca `mo` em `/models` e o cursor de item aparece também quando não há seleção explícita.
- [ ] **T7** Provas: snapshots por modo de cor
  - Atualizar `visual_review_of_a_multi_tool_turn` e acrescentar snapshot em dois modos (com cor e com `NO_COLOR`), para que a paleta única não regrida em silêncio.
  - Nuance: O teste de revisão visual existente é a trava do formato do turno multi-tool (`docs/features/tui-tool-usage.md:105`).
  - [ ] **T7.1** Snapshot do rodapé e do transcript nos dois modos de cor — Dois snapshots (cor e `NO_COLOR`) falham quando a paleta muda e passam no estado atual.
