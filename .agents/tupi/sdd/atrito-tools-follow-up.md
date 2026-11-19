<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# Atrito nas tools: busca literal, opcionais e retomada (`atrito-tools-follow-up`)

**Status:** draft

## Objetivo

Resolver o falso negativo confirmado de `lookup kind=text` em Markdown e verificar, no contrato realmente entregue ao cliente, os opcionais de rotas e a retomada de workflows que restam após `reduzir-atrito-tools-workflows` (docs/features/diagnosticos-e-proximo-passo.md:21-32,72-79,113-149; crates/tupi-tools/src/support/scanner.rs:75-122; crates/tupi-tools/src/tools/lookup/exec.rs:334-386).

## Restrições

- Preservar SDD somente leitura para código e comandos; preparar retomada sem disparar execução nem ampliar `shell.allow` ou adicionar Git/PR/flags livres (docs/decisions/0004-controle-por-tool.md:63-89; docs/features/diagnosticos-e-proximo-passo.md:113-134).
- Preservar o confinamento ao root, filtros de exclusão, guardas de hash e tetos da varredura/saída. Não ampliar silenciosamente a busca sem escopo nem alterar a busca semântica (docs/decisions/0004-controle-por-tool.md:63-89; crates/tupi-tools/src/support/scanner.rs:44-122; docs/features/lookup-tool.md:83-95).
- Não reabrir `reduzir-atrito-tools-workflows` nem reimplementar suas correções sem evidência de regressão; manter o contrato público `lookup(ops)` e `mode` só para compatibilidade do parser (docs/features/diagnosticos-e-proximo-passo.md:21-32).

## Nuances

- O caso `/effort` com `docs/**/*.md` e `docs/**` falha no checkout atual; `docs query` localiza em docs/features/thinking-mode.md:18-37. O motor literal varre arquivos, não depende do índice de docs: o scanner permite apenas `.rs`, `.kt`, `.kts`, e o glob filtra hits depois (crates/tupi-tools/src/support/scanner.rs:75-109; crates/tupi-tools/src/tools/lookup/exec.rs:334-355).
- Recomendação para revisão: ampliar só a busca literal de Markdown quando a consulta declarar escopo por caminho/glob; usar `docs query` para descoberta de conteúdo ou como próximo passo quando o escopo não for coberto. Confirmar a semântica de `*`, `**` e `?` em fixtures antes de alterar compatibilidade (docs/features/lookup-tool.md:11-30; crates/tupi-tools/src/tools/lookup/exec.rs:396-424).
- Campo omitido, `null`, vazio e valor útil não são necessariamente equivalentes. Corrigir primeiro o contrato/adaptador se materializar opcionais; preservar recusa de conflitos reais e valores vazios significativos (crates/tupi-tools/src/tools/edit/params.rs:58-99; crates/tupi-tools/src/tools/exec/args.rs:3-25; crates/tupi-tools/src/tools/lookup/params.rs:262-310,411-450).
- Separar limitação legítima de modo de defeito de descoberta/capacidade; declarar o destino antes do trabalho e jamais anunciar artefato gravado quando pendente (docs/features/diagnosticos-e-proximo-passo.md:113-134; docs/rules/knowledge-placement.md:1-6).

## Tasks

- [ ] **T1** P0 — Eliminar falso negativo na busca literal
  - Criar fixtures Rust e Markdown para materializar o escopo efetivo. Aplicar `glob`/`exclude` à enumeração antes de ler conteúdo e separar a política de extensões de `lookup text` da busca semântica. Proposta para revisão: Markdown em busca literal explicitamente escopada, sem expandir a busca padrão; se um escopo não for coberto, encaminhar a `docs query` ou `lookup lines`. Documentar a semântica do glob e os limites. Fontes: crates/tupi-tools/src/support/scanner.rs:44-145; crates/tupi-tools/src/tools/lookup/exec.rs:313-424; docs/features/lookup-tool.md:11-30; docs/features/diagnosticos-e-proximo-passo.md:72-79.
  - Nuance: Manter ordem determinística, limites, ignorados, confinement ao root e comportamento da busca semântica; não ocultar erro ou busca parcial sob 'sem hits'.
  - [ ] **T1.1** Fixar a reprodução e a matriz de globs — A fixture reproduz `/effort` em Markdown com `docs/**/*.md` e `docs/**`; compara `*` e `*.rs` sob o mesmo root/prefixo, e fixa comportamento de `**`, `?` e `exclude` sem presumir que o relato sobre `*` seja o mesmo defeito.
  - [ ] **T1.2** Corrigir escopo e diagnósticos da varredura literal — Os dois globs relatados devolvem `arquivo:linha` em Markdown, conforme a proposta de escopo explícito. Zero elegíveis, arquivos varridos sem ocorrência e varredura parcial ou erro têm respostas distintas; regressões cobrem ignorados, saída limitada e guardas de root.
- [ ] **T2** P0 — Reproduzir e corrigir opcionais na fronteira do cliente
  - Testar o contrato depois da adaptação para a superfície realmente utilizada, comparando o schema e payload emitidos com a spec nativa. Onde houver injeção de placeholders, preferir corrigir a serialização/adaptação a enfraquecer a validação do domínio. Fontes: crates/tupi-tools/src/tools/lookup/params.rs:262-310,411-450,610-669; crates/tupi-tools/src/tools/edit/params.rs:58-99; crates/tupi-tools/src/tools/exec/args.rs:3-25.
  - Nuance: Se `mode` só reaparecer em versão antiga, registrar versão/superfície e não mexer no parser. Não remover valores vazios globalmente: `new: ""` pode ser a edição pretendida.
  - [ ] **T2.1** Proteger a publicação do contrato de lookup — Snapshots/testes na fronteira de publicação mostram `lookup` com `ops` e sem propriedade `mode`; `ops` unitário e múltiplo passam; conflito real continua recusado e compatibilidade legada continua no parser.
  - [ ] **T2.2** Preservar omissão nos quatro contratos afetados — Testes de ida e volta de chamadas mínimas cobrem `edit` literal sem `symbol`, `exec test/check` sem `task`, `read` sem `symbol` e `sdd status` com slug válido. Se houver materialização, o adaptador deixa de inventar campos. Slug explícito vazio recebe orientação conforme a ação; conflitos reais, âncora vazia e `xtask` sem tarefa continuam recusados; edição com `new: ""` continua possível.
- [ ] **T3** P1 — Detectar workflows incompatíveis antes do trabalho
  - Cobrir invocação de workflow por atalho/prompt com capacidades efetivas do modo, inclusive quando a tool necessária não é anunciada e a recusa normal nem chega a rodar. Planejamento pode usar o mecanismo SDD; persistência de artefato externo fica pendente para execução aprovada, sem trocar o destino. Fontes: crates/tupi-app/src/sdd.rs:249-271; crates/tupi-tools/src/tools/workflow/mod.rs:226-256; docs/features/diagnosticos-e-proximo-passo.md:113-134; docs/rules/knowledge-placement.md:1-6.
  - Nuance: Investigar consulta read-only ao workflow conforme política de exposição; não expor ferramentas genéricas de escrita ou execução no SDD.
  - [ ] **T3.1** Validar capacidades antes de prometer entregáveis — Teste de ponta a ponta invoca Spark em SDD e um workflow incompatível com o modo; antes do primeiro passo incompatível, a resposta indica o que pode ser feito, destino e pendências, e caminho de retomada usando o mesmo slug. Nunca afirma que escreveu o artefato pendente.
  - [ ] **T3.2** Testar retomada sem execução implícita — Retomar `/sdd <slug>` não edita nem executa; pedido explícito em modo execução retoma com o slug e os destinos declarados. Planejamento não exige fechar por inferência.
- [ ] **T4** P2 — Verificar patch sem reabrir escopo de execução
  - Manter as melhorias já concluídas para `patch` e execução; usar os relatos como regressões só se o comportamento atual diferir. Fontes: docs/features/diagnosticos-e-proximo-passo.md:47-70,98-111,136-149.
  - Nuance: Não recontar todo o histórico nem supor que feedback manual mede taxa de retry. `cargo fmt` e Git/PR são decisões separadas de capacidade, não correções deste plano.
  - [ ] **T4.1** Verificar regressões já cobertas e separar pedidos de capacidade — Rodar/registar a validação dos cenários de diff inválido versus conflito de contexto, sem relaxar checagem, atomicidade ou hash; só abrir correção adicional se houver falha reproduzível. Documentar os workarounds enquanto persistirem.
