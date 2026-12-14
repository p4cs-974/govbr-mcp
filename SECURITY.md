# Segurança

## Versões suportadas

Hoje a única versão em avaliação é a **1.0.0-rc.5**: candidata local e ainda não publicada. As 1.0.0-rc.1, 1.0.0-rc.2, 1.0.0-rc.3 e 1.0.0-rc.4, também locais e não publicadas, foram substituídas por ela. Nenhuma versão publicada recebe correções ainda.

## Como relatar uma vulnerabilidade

Não descreva a falha em issue pública.

- Se o repositório https://github.com/p4cs-974/govbr-mcp mostrar o relato privado de vulnerabilidades (aba **Security**, opção **Report a vulnerability**), use essa opção.
- Se essa opção não aparecer, abra uma issue pública pedindo apenas um contato privado. Não inclua nenhum detalhe da falha.

O mantenedor ainda não confirmou se o relato privado está ativo no repositório.

## O que incluir no relato

- A versão (`1.0.0-rc.5`), o sistema e as opções com que o servidor foi iniciado (`--browse`, `--automate-cnis`, `--cnis-pdf` ou `--pick-cnis`).
- Os passos para reproduzir, com dados sintéticos.
- O resultado esperado e o resultado observado.

Não envie:

- PDFs reais de extratos ou de qualquer documento pessoal. Use um PDF sintético.
- CPF, senha, código de verificação, cookies ou capturas de tela com dados pessoais.
- Credenciais de qualquer tipo.

## Escopo

Este relato cobre o servidor `govbr-mcp` deste repositório: o código em `src/`, o pacote de instalação, o guia de etapas (`guide_cnis`) e a automação opt-in do CNIS (`cnis_automation` / `docs/automation.md`).

Problemas no gov.br, no Meu INSS ou no portal do órgão devem ir aos canais oficiais desses serviços. Problemas no Browse, no Zenity ou no Poppler (`pdftotext`) devem ir aos projetos desses programas.

## O que o servidor nunca faz

- Não pede nem recebe CPF, senha ou código. As ferramentas não têm campo para esses dados. O campo de busca de `search_services` aceita texto livre, então não digite dados pessoais nele.
- Não aceita caminho nem URL vindo do agente. Em `open_service`, `guide_cnis` e `cnis_automation`, os parâmetros são campos e identificadores fechados (por exemplo, `{"id":"cnis"}`, `{"step":"login"}` ou `action`/`choice`/`salary_confirmed`), e campos desconhecidos como `url`, `selector`, `script`, `tab` ou `path` são recusados.
- Não lê a pasta de Downloads. Só abre o arquivo indicado pelo operador com `--cnis-pdf` ou escolhido por você no seletor.
- Não abre aba nem diálogo sem chamada explícita de ferramenta. `open_service` abre a aba, `cnis_summary` abre o seletor e `cnis_automation` (`start`) abre uma janela própria e isolada (`newWindow: true`, grupo `govbr-mcp-cnis-<pid>`) somente no modo opt-in `--automate-cnis`. Ao iniciar, o servidor não abre janela, aba nem diálogo.
- Não lê nem altera abas suas em `--automate-cnis`. As origens permitidas (`allowedOrigins`) ficam fixadas em `https://meu.inss.gov.br` e `https://sso.acesso.gov.br`, e qualquer desvio para outra origem interrompe a sessão (`untrusted_origin`).
- Não automatiza login nem contorna captcha. Login, segundo fator (2FA), captcha/hCaptcha e consentimento ocorrem somente com você presente em navegador visível; `cnis_automation` para em `sign_in_required` sem tocar no DOM das telas de login. Operação desassistida, polling/monitoramento, execução em lote e armazenamento ou repasse de credenciais, cookies ou tokens estão fora de escopo.
- No modo `--pick-cnis`, não guarda resultado entre chamadas. Cada chamada é uma nova escolha.
- Em `--automate-cnis`, o clique na opção com remunerações (`vinculos_contribuicoes_remuneracoes`) exige um Sim seu numa janela local do Zenity, independente do agente. O agente não confirma nada por você, e sem essa resposta nada é clicado.
- Não vaza conteúdo de páginas nem faz rede própria. O código em `src/` não tem cliente nem servidor HTTP/TLS, e o `Cargo.lock` não tem crates de HTTP ou TLS; a feature `net` do Tokio aparece apenas pelo transporte stdio do `rmcp` (`tokio feature "net"` ← `rmcp feature "transport-io"`). Ele só executa programas locais: `browse`, `zenity` e `pdftotext`. Em `cnis_automation`, texto de página, DOM, URLs, títulos e logs do navegador não entram nas respostas MCP nem no `stderr`. O que o Browse faz na rede é responsabilidade do próprio Browse.
- Não grava arquivos nem comprova autenticidade. O servidor não escreve arquivos próprios (no modo `--pick-cnis`, o GTK pode registrar o arquivo em `recently-used.xbel`). Os resultados existem só enquanto o processo roda.
- Não confirma download em disco. Em `guide_cnis` (`done`), a confirmação é sua; em `cnis_automation`, `download_observed` e `download_requested_unverified` não comprovam gravação em disco, origem, titularidade nem autenticidade do PDF.
- **Escopo institucional e validação (V1-09):** `--automate-cnis` foi testado contra um portal sintético local. Uma única execução supervisionada no Meu INSS real, em 14/12/2026, chegou às opções do extrato e baixou `vinculos_contribuicoes`. Seguem sem verificação ao vivo o caminho de busca, a entrada por banco, QR code e certificado digital, e as opções `vinculos_contribuicoes_remuneracoes` e `contribuicoes_ano_civil`. Não há autorização expressa de gov.br, INSS, Serpro ou Receita Federal (e ausência de cláusula proibitiva em termos não equivale a permissão). Serviços da Receita Federal (`cpf`, `fiscal`, `ir`) não são automatizados.

## Verificar a integridade do pacote

Antes de instalar, confira o arquivo com o `.sha256` que acompanha o pacote:

```sh
sha256sum -c govbr-mcp-1.0.0-rc.5-x86_64-unknown-linux-gnu.tar.gz.sha256
```

Instale só se a saída terminar com `OK`.
