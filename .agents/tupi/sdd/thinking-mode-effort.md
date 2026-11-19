<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# Thinking mode ajustável: /effort &lt;mode&gt; e ctrl+t (`thinking-mode-effort`)

**Status:** completed

## Objetivo

Permitir trocar o esforço de raciocínio (thinking mode) em tempo de sessão, por `/effort <mode>` e pelo atalho ctrl+t, com o nível viajando no `ChatRequest` até cada provider (DeepSeek, Antigravity/Gemini-Claude, OpenAI plano) e visível na TUI. Hoje não existe botão: `ChatRequest` carrega só model/messages/tools/max_tokens (crates/tupi-kernel/src/provider.rs:10-38) e o tier do Antigravity é derivado apenas do nome do modelo (crates/tupi-providers/src/antigravity_thinking.rs:41-56).

## Restrições

- Padrão `auto` não muda comportamento observável: hoje o body do DeepSeek não manda `thinking` (crates/tupi-providers/src/deepseek.rs:364) e o Antigravity só manda thinkingConfig quando o nome do modelo traz tier (crates/tupi-providers/src/antigravity.rs:487-495). `auto` = omitir campo e deixar o tier do nome mandar.
- Não quebrar a API de `ChatRequest`: acréscimo é `Option`, com builder, para que `ChatRequest::new` siga válido em todos os chamadores (crates/tupi-kernel/src/provider.rs:18-38).
- Só emitir campo que o provider aceita: `reasoning.effort` na Responses API (crates/tupi-providers/src/openai_plan.rs:1007-1030), `thinkingConfig.thinkingBudget` no Antigravity, `reasoning_effort` no DeepSeek — nada de campo universal inventado.
- Config nova em `configs/*.ron` segue o padrão de `token.rs`: arquivo opcional, `serde(default, deny_unknown_fields)`, erro vira aviso no log e cai no padrão (crates/tupi/src/token.rs:14-89).
- Atalho ctrl+letra só entra se não for digitável: `is_shortcut_char` já descarta AltGr (crates/tupi-tui/src/run.rs:536-543, 764-766).
- Nada de reescrever arquivo inteiro: edição cirúrgica com hash em cada ponto de wire.

## Nuances

- DECISÕES CONFIRMADAS (2026-02, usuário): (1) escada única `auto|off|low|medium|high|xhigh`, reusando os budgets do Antigravity, com `auto` como padrão; (2) três camadas — `configs/thinking.ron` é o default do repositório, a escolha de sessão persiste em redb (`save_setting`) e sobrevive ao restart; (3) a troca vale a partir do próximo passo do turno: o nível é lido do atômico no laço de passos (crates/tupi-app/src/app.rs:1374-1380), não capturado antes do spawn; (4) DeepSeek usa `reasoning_effort` (compatível OpenAI) e o campo só vai quando o modo não é `auto`; (5) ctrl+t fica.
- Antigravity: tier vira `thinkingBudget` (low 1024 / medium 4096 / high 16384 / xhigh 32768) e `off` remove o thinkingConfig; esforço explícito vence o tier do nome do modelo e Claude mantém o piso de saída `CLAUDE_THINKING_MAX_OUTPUT_TOKENS` = 64k (crates/tupi-providers/src/antigravity_thinking.rs:7-91, crates/tupi-providers/src/antigravity.rs:478-495).
- DeepSeek: em thinking mode com tools o provedor exige `reasoning_content` de volta em todo turno do assistente, inclusive vazio (crates/tupi-providers/src/deepseek.rs:256-299). `off` não pode remover esse reenvio quando já houver tools no request.
- TUI: o dispatch de `/` é cadeia de if/else em run.rs:330-488; comando novo entra ali, em `COMMANDS`/sugestões (crates/tupi-tui/src/state.rs:6-14) e no rodapé de atalhos (crates/tupi-tui/src/run.rs:1428-1442).
- App: comando novo entra em `Command`/`CommandOutcome` (crates/tupi-kernel/src/command.rs:40-143) e no `handle` (crates/tupi-app/src/app.rs:2300-2360); persistência usa `store.save_setting` como `/enable-show-prompts-messages` (crates/tupi-app/src/app.rs:2340-2354).
- `/effort` sem argumento não é erro: mostra o nível atual e a lista aceita, gastando zero token.
- O prompt renderizado em debug/telemetria sai de `crate::debug::render_prompt(&request)` (crates/tupi-app/src/app.rs:1382-1390): o esforço precisa aparecer ali, senão a depuração de prompt mente.

## Tasks

- [x] **T1** Domínio e kernel: nível de esforço como valor de primeira classe
  - Criar `ThinkingMode`/`Effort` (valores a confirmar com o usuário) em tupi-domain, campo `Option` + builder em `ChatRequest` (crates/tupi-kernel/src/provider.rs:10-38), `Command::SetThinking`/`CycleThinking` e `CommandOutcome::ThinkingChanged`, e evento de domínio para a UI atualizar o rodapé (padrão de `Event::ModeChanged`, crates/tupi-domain/src/lib.rs:262).
  - [x] **T1.1** Enum com parse/Display e lista canônica de valores — `ThinkingMode::parse` aceita os nomes canônicos e aliases decididos; `Display` devolve o nome que `/effort` mostra; teste cobre ida e volta e valor inválido.
  - [x] **T1.2** `ChatRequest` ganha `thinking: Option<ThinkingMode>` + builder — `ChatRequest::new(...)` compila sem mudança; `with_thinking` existe; nenhum provider é obrigado a tratar o campo.
  - [x] **T1.3** `Command`/`CommandOutcome` e `Event` para a troca — Comando despachável pela TUI devolve o nível aplicado; evento publicado para o rodapé.
- [x] **T2** Providers: traduzir o esforço para o campo de cada API
  - Antigravity: override do tier do nome do modelo, mantendo piso de saída do Claude (crates/tupi-providers/src/antigravity_thinking.rs:41-91, crates/tupi-providers/src/antigravity.rs:478-495). OpenAI plano: `reasoning.effort` (crates/tupi-providers/src/openai_plan.rs:1007-1030). DeepSeek: só se o backend aceitar — decidir entre `thinking` explícito e ausência (crates/tupi-providers/src/deepseek.rs:256-321, teste em :364).
  - [x] **T2.1** Antigravity: esforço explícito vence o tier do nome — Teste de body mostra `thinkingBudget` do esforço escolhido para modelo sem tier e para modelo com tier; `maxOutputTokens` do Claude nunca cai abaixo do piso.
  - [x] **T2.2** OpenAI plano: `reasoning.effort` — Body com esforço traz `reasoning.effort`; sem esforço o campo não existe (teste de omissão).
  - [x] **T2.3** DeepSeek: campo correto e compatibilidade de `reasoning_content` — Body sem esforço continua sem `thinking`; com esforço manda o campo acordado; `reasoning_content` de turnos do assistente segue presente quando há tools.
- [x] **T3** App: estado, persistência e propagação ao turno
  - Guardar o nível em `App` (atômico, como `show_prompts`, crates/tupi-app/src/app.rs:816), persistir em redb (`save_setting`, crates/tupi-app/src/app.rs:2340-2354), expor builder de padrão, e injetar no `ChatRequest` montado por passo (crates/tupi-app/src/app.rs:1374-1380).
  - [x] **T3.1** Estado do app + leitura no boot — Nível salvo é lido na inicialização e vira padrão do processo; ausência cai no default decidido.
  - [x] **T3.2** Comando aplica e persiste — `/effort high` grava o setting e publica evento; valor inválido volta erro com a lista de aceitos, sem gravar nada.
  - [x] **T3.3** Request carrega o nível — Teste de integração com provider falso vê o nível no `ChatRequest` do próximo passo; troca no meio do turno não corrompe o passo em andamento.
- [x] **T4** TUI: `/effort <mode>`, ctrl+t e visibilidade
  - Dispatch do comando (crates/tupi-tui/src/run.rs:330-488), sugestões (crates/tupi-tui/src/state.rs:6-14), atalho ctrl+t ciclando os níveis com aviso, e o nível no rodapé de detalhes/atalhos (crates/tupi-tui/src/run.rs:1353-1442).
  - [x] **T4.1** `/effort` no dispatch e nas sugestões — `/effort` sem argumento mostra o uso e o nível atual; com argumento troca e deixa aviso; aparece em `COMMANDS`.
  - [x] **T4.2** ctrl+t cicla o nível — ctrl+t não insere caractere, cicla na ordem canônica, publica aviso e atualiza o rodapé; funcionar com overlay fechado e não conflitar com ctrl+o/ctrl+c/ctrl+q.
  - [x] **T4.3** Rodapé/placar mostra o nível — Rodapé exibe o esforço atual junto de modo/modelo; largura estreita não estoura a linha.
- [x] **T5** Config, docs e regressões
  - Config opcional `configs/thinking.ron` no padrão de `token.rs` (crates/tupi/src/token.rs:14-89), decisão registrada em `docs/decisions/` e docs de convenção atualizadas; testes de ausência/valor inválido do arquivo.
  - [x] **T5.1** `configs/thinking.ron` opcional — Arquivo ausente cai no default com aviso no log; campo desconhecido é recusado; arquivo versionado é válido (teste espelhando token.rs).
  - [x] **T5.2** ADR da escolha de esforço e do mapeamento por provider — ADR em docs/decisions/ descreve alternativa rejeitada (só nome de modelo com tier) e consequências (piso do Claude, custo).
  - [x] **T5.3** Suíte verde — `cargo test -p tupi-kernel -p tupi-providers -p tupi-app -p tupi-tui -p tupi` passa; nenhum teste antigo de body quebra sem justificativa.
