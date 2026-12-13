# Segurança

## Versões suportadas

Hoje a única versão em avaliação é a **1.0.0-rc.3**: candidata local e ainda não publicada. As 1.0.0-rc.1 e 1.0.0-rc.2, também locais e não publicadas, foram substituídas por ela. Nenhuma versão publicada recebe correções ainda.

## Como relatar uma vulnerabilidade

Não descreva a falha em issue pública.

- Se o repositório https://github.com/p4cs-974/govbr-mcp mostrar o relato privado de vulnerabilidades (aba **Security**, opção **Report a vulnerability**), use essa opção.
- Se essa opção não aparecer, abra uma issue pública pedindo apenas um contato privado. Não inclua nenhum detalhe da falha.

O mantenedor ainda não confirmou se o relato privado está ativo no repositório.

## O que incluir no relato

- A versão (`1.0.0-rc.3`), o sistema e as opções com que o servidor foi iniciado (`--browse`, `--cnis-pdf` ou `--pick-cnis`).
- Os passos para reproduzir, com dados sintéticos.
- O resultado esperado e o resultado observado.

Não envie:

- PDFs reais de extratos ou de qualquer documento pessoal. Use um PDF sintético.
- CPF, senha, código de verificação, cookies ou capturas de tela com dados pessoais.
- Credenciais de qualquer tipo.

## Escopo

Este relato cobre o servidor `govbr-mcp` deste repositório: o código em `src/`, o pacote de instalação e o guia de etapas.

Problemas no gov.br, no Meu INSS ou no portal do órgão devem ir aos canais oficiais desses serviços. Problemas no Browse, no Zenity ou no Poppler (`pdftotext`) devem ir aos projetos desses programas.

## O que o servidor nunca faz

- Não pede nem recebe CPF, senha ou código. As ferramentas não têm campo para esses dados. O campo de busca de `search_services` aceita texto livre, então não digite dados pessoais nele.
- Não aceita caminho nem URL vindo do agente. Os parâmetros são identificadores fechados, como `{"id":"cnis"}` e `{"step":"login"}`, e campos desconhecidos são recusados.
- Não lê a pasta de Downloads. Só abre o arquivo indicado pelo operador com `--cnis-pdf` ou escolhido por você no seletor.
- Não abre aba nem diálogo sem chamada explícita de ferramenta. `open_service` abre a aba, e `cnis_summary` abre o seletor. Ao iniciar, o servidor não abre aba nem diálogo.
- No modo `--pick-cnis`, não guarda resultado entre chamadas. Cada chamada é uma nova escolha.
- Não envia dados pela rede. O código em `src/` não tem cliente nem servidor de rede, e o `Cargo.lock` não tem crates de HTTP ou TLS. A feature `net` do Tokio aparece só porque o transporte stdio do rmcp a pede (`tokio feature "net"` ← `rmcp feature "transport-io"`, em `cargo tree -e features -i tokio`). Ele só executa programas locais: `browse`, `zenity` e `pdftotext`. Se você usa o Browse, o que ele faz depois é responsabilidade do próprio Browse.
- Não grava arquivos. O servidor não escreve nenhum arquivo. Em área de trabalho real, o GTK pode registrar o PDF escolhido em `recently-used.xbel`, no modo `--pick-cnis`. Os resultados existem só enquanto o processo roda.
- Não confirma download. Em `done`, a confirmação é sua, e o servidor não lê o PDF nessa etapa.

## Verificar a integridade do pacote

Antes de instalar, confira o arquivo com o `.sha256` que acompanha o pacote:

```sh
sha256sum -c govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu.tar.gz.sha256
```

Instale só se a saída terminar com `OK`.
