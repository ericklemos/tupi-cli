<!-- Gerado automaticamente pelo tupi (somente leitura; fonte de verdade no banco local). -->

# 💡 Spark: Tupi Contrato de Contexto (`spark-contrato-de-contexto`)

**Status:** draft

## Objetivo

Testar Tupi Contrato de Contexto: declarar a entrega, as evidências obrigatórias e a condição de parada; manter busca, paginação e contagem mecânica fora da conversa, devolvendo ao modelo só evidência atribuível e reabrível. Reduzir conjuntamente fatura por tarefa aprovada e ocupação de contexto no pico; a sobrecarga recorrente de schemas é um controle relevante (docs/perf/turn-latency.md:40-58).

## Restrições

- Planejamento apenas. Começar por sessões interativas como hipótese; estender a SDD somente após sinal.
- Comparar com configuração atual, mantendo provedor, modelo e tarefas; separar partidas frias/quentes, tokens faturáveis/cacheados, saída, latência e retrabalho (docs/decisions/0005-expose-all.md:24-30).
- Não cortar evidência obrigatória, não declarar sucesso sem verificação, não presumir cache gratuito nem mudar o conjunto atual de ferramentas no primeiro piloto.

## Nuances

- Separar custo total por tarefa aprovada, incluindo falhas e retomadas, de pico de tokens de entrada e retenção da evidência; cache de prefixo pode baratear sem desocupar a janela (docs/decisions/0005-expose-all.md:24-30).
- Não tratar estimativa local e uso reportado como equivalentes, nem somar schema à estimativa para prever a entrada faturada (docs/perf/turn-latency.md:80-86).
- Distinguir a aposta de Tupi Delta: o critério é necessidade para a entrega, não repetição ou hash inalterado (.agents/journals/spark.md:51-74).

## Tasks

- [ ] **baseline** Montar a bancada pareada
  - Pilotar em 12 tarefas interativas pareadas, com a mesma revisão, configuração, modelo e gabarito. Controlar partidas frias e quentes; separar entrada, saída, cache, pico e latência (docs/perf/turn-latency.md:40-58,80-86; docs/decisions/0005-expose-all.md:24-30).
  - [ ] **medir** Medir a linha de base — Cada tarefa tem evidências obrigatórias, critério de aprovação e medição do fluxo atual, incluindo falhas e retomadas.
- [ ] **piloto** Testar antes de automatizar
  - Simular a seleção de evidências manualmente com regras fixas; sem alterar código nem conjunto de ferramentas. Medir também o custo da triagem se vier a exigir processamento pago. Seleção por necessidade, não por reuso (.agents/journals/spark.md:51-74); manter a condição de cache sob controle (docs/decisions/0005-expose-all.md:24-30).
  - [ ] **comparar** Testar o Contrato de Contexto — Comparar os pares. Sinal inicial: pelo menos 30% de queda tanto no custo total por aprovação quanto na mediana do pico de entrada, sem menos aprovações nem perda de evidência obrigatória; relatar latência e reaberturas. Se só um lado cair, não avançar com a tese conjunta.
