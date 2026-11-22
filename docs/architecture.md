## docs/architecture.md
# Arquitetura

## Camadas

O binário interativo é cliente ACP. Ele abre uma sessão por vez com
`codex-acp` ou `opencode acp`, usando JSON-RPC v1 por stdio. Não há fallback
para o fluxo histórico de completions:

| crate | papel |
|---|---|
| `tupi-domain` | tipos puros (`Session`, `Message`, `Event`) |
| `tupi-kernel` | contrato de sessão de agente e contratos históricos do microkernel |
| `tupi-acp` | catálogo de executáveis, transporte ACP e eventos do agente |
| `tupi-providers` | adaptadores históricos, fora do binário interativo |
| `tupi-tools` | AST, orçamento, store/peek, ledger, grafo e as tools |
| `tupi-app` | handlers e loop de tools históricos, fora do fluxo ACP |
| `tupi-tui` | ratatui: `/acp`, prompts, streaming e decisões de permissão |
| `tupi` | seleção local, composição da sessão e servidor `tupi-docs` |

## Fronteiras

- A TUI conhece apenas o contrato de sessão. Modelo, contexto, autenticação
  e ferramentas próprias pertencem ao agente. A TUI não aprova pedidos
  recebidos sem interação, nem controla ações não mediadas pelo ACP.
- Ao abrir a sessão, o Tupi envia o servidor stdio `tupi-docs` em `mcpServers`.
  Ele só consulta `docs_folders` (`map/query/read`), com índice lexical em
  memória. A configuração enviada não confirma que o MCP foi conectado.
- A escolha de `/acp` é local por projeto e guarda apenas o ID; não persiste
  conversas ACP, nem transporta o histórico ao trocar de agente.

## Fronteiras históricas

As regras abaixo descrevem componentes mantidos no workspace, mas não
orquestrados pelo binário no modo ACP.

- Efeito colateral (rede, arquivo, banco) fica na borda: `tupi` e `tupi-tools`.
- O root das leituras de tool é o diretório onde o Tupi foi aberto; caminho que
  escapa dele é recusado.
- Medição de tempo pertence a quem executa: `Event::ToolFinished` carrega
  `duration_us` medido por `tupi-app`; o consumidor formata o número, nunca o
  reinventa a partir de `Instant` (o evento atravessa o bus e chega tarde).
- Subcomando de manutenção não sobe a pilha da TUI: `tupi install` responde no
  `main` antes de env, redb e provider (ver
  [`features/tupi-install.md`](features/tupi-install.md)).
- Poder de execução só encolhe: o `shell` recusa antes de rodar o que está fora
  da allowlist e nenhuma correção dele amplia o que pode ser executado (ver
  [`features/shell-tool.md`](features/shell-tool.md)).
- Orçamento de contexto é decidido em `tupi-app` e a poda em `tupi-domain`: o
  piso fixo do passo é somado num ponto só e subtraído **antes** de derivar o
  alvo de mensagens (ver
  [`features/context-budget.md`](features/context-budget.md)).

## Componentes

- **Grafo e busca** (`tupi-tools`): walk + parse paralelos, cache de grafo com
  single-flight, busca lexical sobre os símbolos; números em
  [`perf/baseline.md`](perf/baseline.md).
- **Tools** (`tupi-tools`): `read`/`search`/`map`/`peek`, edição com hash,
  `exec`/`test_many`, grafo e web. `AGENTS.md` é gerado por `setup`. O `shell` é
  inspeção crua: allowlist restrita, recusa que ensina a alternativa e nenhuma
  memória de projeto no resultado (ver
  [`features/shell-tool.md`](features/shell-tool.md)).
- **Janela de contexto** (`tupi-domain::context` + `plan_context` em
  `tupi-app`): piso fixo nomeado (`StepFixedTokens`), dedup por
  `(path, blake3)` antes do shrink e escala de correção que só desce dentro do
  turno (ver [`features/context-budget.md`](features/context-budget.md)).
- **Cliente MCP** (`tupi-tools::mcp`): a seção `mcp` do `ai.project.json` vira
  uma tool só (`servers`/`tools`/`call`), JSON-RPC 2.0 por stdio com timeout por
  leitura, spawn lazy e filho ceifado no drop; `type: "remote"` é recusado até a
  T6 (ver [`features/mcp.md`](features/mcp.md)).
- **Transcript da TUI**: `ChatState` guarda o relógio e a duração de cada tool;
  `transcript_layout_at` desenha linha viva, glifo por categoria e indentação de
  sub-chamadas (ver [`features/tui-tool-usage.md`](features/tui-tool-usage.md)).
- **Sessão**: redb local (`$XDG_DATA_HOME/tupi/tupi.redb`), ledger e state por
  repositório.
- **Instalação**: `crates/tupi/src/install.rs` — `bin_dir`, `detect_shell`,
  `rc_path`, `block`, `apply`, `plan`, `run`; testes hermetizados com ambiente
  injetado.
