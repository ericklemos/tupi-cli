<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# Reduzir atrito nas tools e workflows (`reduzir-atrito-tools-workflows`)

**Status:** completed

## Objetivo

Reduzir o retrabalho dos relatos de feedback: primeiro corrigir o schema publicado de lookup, preservar diagnósticos de testes e verificar compatibilidade dos workflows com o modo; depois melhorar diagnósticos de patch/map/web/build e normalizar métricas. Referências: crates/tupi-tools/src/tools/lookup/params.rs:189-193; crates/tupi-tools/src/tools/patch/mod.rs:228-312; docs/decisions/0004-controle-por-tool.md:63-89.

## Restrições

- Preservar SDD somente leitura para código, guardas de root/hash e política de execução: não ampliar shell.allow, não aceitar flags arbitrárias nem criar bypass (docs/decisions/0004-controle-por-tool.md:63-89,93-115).
- Validações que aumentem poder de execução ficam fora desta iniciativa sem decisão arquitetural explícita; priorizar diagnóstico e operações nativas que preservem o contrato (docs/decisions/0004-controle-por-tool.md:63-89).

## Nuances

- Distinguir recusa por política, entrada malformada, falha de infraestrutura e ausência real de resultado; dar próximo passo compatível com o modo (docs/decisions/0004-controle-por-tool.md:63-89).
- Manter .agents/results e .agents/journals na chave de cache quando usados; não trocar silenciosamente o destino de um artefato (docs/decisions/0001-cache-do-exec.md:147-165).
- Preservar a regra de não executar ao meramente retomar uma spec e manter os limites numéricos de saída (docs/decisions/0004-controle-por-tool.md:63-89).

## Tasks

- [x] **T1** P0 — Corrigir o contrato de lookup
  - Fazer ops ser o formato canônico no contrato exposto; manter compatibilidade do parser com mode quando aplicável. Fonte: crates/tupi-tools/src/tools/lookup/params.rs:189-193.
  - [x] **T1.1** Corrigir schema e testar a interface publicada — O schema publicado não anuncia um atalho incompleto; chamadas com uma operação e múltiplas operações executam a partir do contrato publicado.
- [x] **T2** P0 — Tornar testes vermelhos diagnosticáveis
  - Preservar falhas de teste no orçamento de saída sem desabilitar truncamento, e manter a política de cache. Referências: docs/decisions/0004-controle-por-tool.md:63-89; docs/decisions/0001-cache-do-exec.md:147-165.
  - [x] **T2.1** Priorizar detalhes de falha nas duas tools — Fixtures vermelhas via exec e test_many devolvem mensagem de assert e nome ou localização na primeira chamada; saída não associável continua consultável via paginação.
- [x] **T3** P0 — Evitar workflows que falham tarde por falta de capacidade
  - Verificar capacidades antes do primeiro passo do workflow; respeitar separação SDD/execução e não executar ao retomar spec. Fonte: docs/decisions/0004-controle-por-tool.md:63-89.
  - [x] **T3.1** Diagnosticar incompatibilidade de modo e facilitar retomada — Pedido de planejamento e implementação em modo SDD deixa indicação clara de como seguir com o mesmo slug; retomar não dispara edição sem pedido.
  - [x] **T3.2** Alinhar contratos do Spark e de docs com o modo — O Spark persiste os entregáveis por mecanismo já permitido ou declara antecipadamente o destino alternativo na spec; fluxo de docs separa consulta de reindexação e não promete ação indisponível.
- [x] **T4** P1 — Melhorar diagnósticos e alternativas
  - Melhorar mensagens sem flexibilizar guardas. Fontes: crates/tupi-tools/src/tools/patch/mod.rs:228-312; docs/decisions/0004-controle-por-tool.md:63-89,93-115.
  - [x] **T4.1** Diagnosticar falhas de patch e orientar rename — Testes cobrem linha em branco, hunk com pouco contexto e lote de 45 mudanças, com distinção entre sintaxe inválida e conflito; orientar edição literal com hash para declaração e validação das referências no rename.
  - [x] **T4.2** Distinguir ausência de resultado de indisponibilidade — Markdown fora do índice não é rotulado como diretório vazio; busca concluída sem hits não é rotulada como falha de rede, e vice-versa.
  - [x] **T4.3** Dar alternativas acionáveis sem ampliar shell — Recusas indicam alternativas permitidas para build e diagnóstico de modelo gerenciado; Colab desconectado recebe verificação manual reproduzível. Operação nova que amplie execução é registrada como decisão pendente, não implementada.
- [x] **T5** P1 — Medir o retrabalho
  - Normalizar as unidades presentes no JSONL fornecido sem perder dados históricos; seguir orientação de contratos mensuráveis em docs/decisions/0004-controle-por-tool.md:63-89.
  - [x] **T5.1** Normalizar timestamps e estabelecer a linha de base — Registros legados de 10 e 13 dígitos são normalizados em teste; desvios ficam sinalizados. Relatório distingue causa, modo e operação quando conhecidos e declara limites de medir retries, recusas tardias e retomadas.
