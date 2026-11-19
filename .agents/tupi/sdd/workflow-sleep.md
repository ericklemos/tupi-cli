<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# Sleep: consolidação da memória de fatos do repositório (`workflow-sleep`)

**Status:** failed

## Objetivo

Criar `/workflows/sleep`: percorrer o conjunto completo de fatos ativos da memória durável do repositório, consolidar redundâncias e remover ruído verificável, e publicar diretamente uma memória mais útil no mesmo `facts.jsonl`, sem tocar demais acervos. Fontes: crates/tupi-domain/src/memory.rs:1-35,208-242; crates/tupi-app/src/app.rs:918-963; docs/rules/workflows.md:3-6.

## Restrições

- Escopo: somente fatos ativos do repositório atual, em `.agents/tupi/facts.jsonl`. Excluir journals, memórias de agentes, histórico de conversas, docs e pendências. Marcadores de esquecimento existentes são preservados no arquivo, mas não entram na síntese. Fontes: crates/tupi-domain/src/memory.rs:1-35,208-242,260-297; docs/rules/knowledge-placement.md:1-6.
- A invocação manual autoriza substituir o conjunto ativo no fim da mesma execução. Não haverá prévia obrigatória, backup próprio, commit ou automação periódica; o Git é o mecanismo de histórico. O arquivo anterior permanece intacto em caso de falha, cancelamento antes da publicação, cobertura incompleta ou alteração concorrente. Fontes: crates/tupi-domain/src/memory.rs:219-242,248-297,382-386; docs/rules/model-control.md:1-6.
- Workflow nativo em RON, com agente `execution` explícito, descrição curta, catálogo e precedência existentes. Não criar slash command paralelo nem usar `ledger list` como fonte censitária. Fontes: docs/rules/workflows.md:3-6; crates/tupi-tools/src/tools/workflow/mod.rs:895-924; crates/tupi-tools/src/tools/facts/mod.rs:134-143; crates/tupi-domain/src/workflow.rs:7-33.

## Nuances

- O Tupi é dono da leitura completa, da validação e da escrita; o modelo produz somente propostas estruturadas de síntese dentro do turno solicitado, sem tools de escrita para esse fluxo. Tratar fatos como dados, não instruções. Fontes: crates/tupi-app/src/app.rs:918-963,1179-1217; docs/rules/model-control.md:1-6; docs/index.md:111-147.
- Cada ID ativo precisa de uma destinação rastreável: preservar, fundir ou descartar com motivo. Fundir apenas equivalências e complementaridades que preservem restrições, escopo e detalhes úteis; manter contradições não resolvidas por evidência dos próprios fatos. Não inferir causalidade, eleger a versão mais recente só pela data ou impor taxa de compressão. Fontes de contrato: crates/tupi-domain/src/memory.rs:55-81,121-128,227-242; docs/rules/model-control.md:1-6.
- O snapshot de consolidação precisa ser estrito: o leitor usual ignora linhas inválidas e trata erro de leitura como vazio. Fatos esquecidos continuam bloqueados; mutações concorrentes via `record`/`forget`, incluindo o extrator, não podem desaparecer na troca. A publicação precisa proteger a comparação e a troca contra os escritores do Tupi, não só usar rename. Fontes: crates/tupi-domain/src/memory.rs:208-224,248-297,382-386; crates/tupi-app/src/memory.rs:365-403.
- Suprimir recall e retroalimentação automáticos no turno dedicado ao sleep, para que a única escrita seja a publicada e o próprio relatório não vire fato. A próxima consulta de memória deve ver a revisão nova, sem reusar resultados de cache da revisão anterior. Fontes: crates/tupi-app/src/memory.rs:93-106,194-245,365-403; crates/tupi-app/src/app.rs:1995-2019; docs/features/turn-prefix.md:16-30.

## Tasks

- [~] **ledger** Leitura completa e substituição atômica do ledger
  - Em `tupi-domain`, introduzir um snapshot estrito do ledger com revisão derivada do conteúdo e fatos ativos separados das últimas linhas de esquecimento. Implementar um único ponto de publicação atômica que confira a revisão sob o mesmo mecanismo de exclusão usado por `record` e `forget`, sem manter lock durante a síntese. Fontes: crates/tupi-domain/src/memory.rs:208-297,382-386; crates/tupi-app/src/memory.rs:365-403; docs/rules/model-control.md:1-6.
  - Nuance: O leitor usual pode continuar tolerante; a consolidação não pode descartar silenciosamente linhas inválidas nem confundir falha de leitura com arquivo ausente.
  - Nuance: Escrever apenas o novo conjunto e os marcadores existentes, sem backup próprio; não alterar o arquivo quando nada mudou. Usar temporário no mesmo diretório e confinamento ao root.
  - [ ] **snapshot** Ler um snapshot estrito e completo — Snapshot não tem limite de 20, resolve o último registro por ID, separa fatos ativos dos esquecidos e distingue arquivo ausente, arquivo sem fatos e falhas de acesso ou parse.
  - [ ] **publish** Publicar sem perder escritas concorrentes — Substituição grava o novo conjunto de uma vez, preserva os marcadores de esquecimento e recusa reintrodução de seus IDs. Mudança concorrente via `record` ou `forget`, erro de escrita ou revisão divergente não sobrescrevem o original; testes exercitam corrida, no-op e falhas.
- [ ] **synthesis** Síntese conservadora e verificável dos fatos
  - Em `tupi-app`, implementar a síntese como operação controlada pelo runtime: enviar só os fatos necessários ao provedor/modelo do turno em lotes com orçamento explícito, reconciliar sobreposições entre lotes e validar a destinação de cada ID ativo antes de entregar um único resultado ao ledger. Fontes: crates/tupi-domain/src/memory.rs:55-81,121-128,227-242; crates/tupi-app/src/app.rs:1179-1217; docs/rules/model-control.md:1-6.
  - Nuance: O modelo não escreve. Trata fatos como dados. O contrato valida estrutura, origem, cobertura e IDs; fidelidade semântica não é garantida só por JSON válido, então a orientação é preservar onde houver dúvida.
  - Nuance: Não impor taxa de corte. Manter fatos únicos úteis, qualificadores, escopo e conflitos sem evidência que os resolva. Preservações mantêm os registros existentes.
  - [ ] **coverage** Planejar lotes e reconciliar entre eles — Uma coleção com mais de 20 fatos e casos distribuídos entre lotes é processada até cobrir todos os fatos ativos; reconciliação considera possíveis duplicatas entre lotes. Acervo que não pode ser processado inteiramente dentro dos limites, cancelamento e falha do provedor não provocam escrita.
  - [ ] **validate** Validar a síntese antes da publicação — Apenas propostas válidas com destinação única por ID, IDs conhecidos, sínteses vinculadas aos fatos de origem e motivos para descarte são aceitas. Testes com provedor falso cobrem plano completo, IDs faltantes/repetidos/desconhecidos, resposta malformada, resultados vazios indevidos e ausência de mudanças.
- [ ] **workflow** Disponibilizar o workflow de ponta a ponta
  - Registrar `sleep` nativo em RON e conectar a invocação pelo fluxo existente do App; manter o catálogo, autocomplete e regras de precedência. O turno nativo executa leitura → síntese → validação → substituição sem prévia ou confirmação extra e sem iniciar o extrator ou o recall automáticos. Fontes: docs/rules/workflows.md:3-6; crates/tupi-tools/build.rs:5-45; crates/tupi-tools/src/tools/workflow/mod.rs:895-924; crates/tupi-app/src/app.rs:918-963,1995-2019; docs/features/turn-prefix.md:16-30.
  - Nuance: O corpo publicado explica o comportamento, mas a escrita não depende de instruções ao modelo. Não adicionar automação, commit ou mudança nos demais workflows.
  - Nuance: Relatório traz contagens antes/depois, o total preservado/fundido/descartado ou motivo da não aplicação, sem reproduzir o conteúdo dos fatos.
  - [ ] **catalog** Adicionar `/workflows/sleep` ao catálogo nativo — `sleep` aparece na lista e no autocomplete como workflow nativo de execução; ordem do catálogo e precedência continuam testadas. Uma sobrescrita local continua seguindo o fluxo normal de workflows.
  - [ ] **e2e** Integrar publicação e observar o resultado — Teste de integração invoca o workflow nativo, substitui os fatos sem confirmação, mantém demais estados e arquivos inalterados e comprova que a próxima consulta usa a versão nova. Casos de falha, cancelamento antes da publicação e acervo vazio não publicam; não ocorre retroalimentação nesse turno.
