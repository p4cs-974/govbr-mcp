# Automação do extrato CNIS (`--automate-cnis`)

Este documento descreve a automação opcional da jornada do CNIS no Meu INSS pela ferramenta `cnis_automation`.

> **Aviso.** O `govbr-mcp` é não oficial e não tem vínculo nem autorização expressa de gov.br, INSS, Serpro ou Receita Federal. A automação abaixo foi verificada **apenas contra um portal sintético local** (com Anomaly Browse 0.4.0) e **ainda não foi testada no Meu INSS / gov.br em produção**. Você continua responsável pelo login humano em janela visível, pelas autorizações e pela conferência do documento baixado.

## O que é e como ativar

A flag `--automate-cnis` habilita a ferramenta `cnis_automation`, que conduz a navegação no Meu INSS usando uma janela própria do navegador controlada pelo Browse da Anomaly.

```text
govbr-mcp [--browse] [--automate-cnis] [--cnis-pdf CAMINHO | --pick-cnis]
```

Por padrão, a automação fica desligada e `cnis_automation` não aparece em `tools/list`. Para ativar, passe `--automate-cnis` nos argumentos do servidor no cliente MCP:

```json
{
  "mcpServers": {
    "govbr": {
      "command": "/caminho/absoluto/govbr-mcp",
      "args": ["--automate-cnis"]
    }
  }
}
```

Junto dessa configuração, ajuste o timeout de ferramenta do cliente para **pelo menos 180 s** (`tool_timeout_sec = 180` na seção `[mcp_servers.govbr]` do `config.toml` da Codex CLI, `MCP_TOOL_TIMEOUT=180000` no ambiente do Claude Code ou `timeout.execution: 180000` no OpenCode).

Regras da flag e dependências:

- `--automate-cnis` é independente de `--browse`, `--cnis-pdf` e `--pick-cnis`. Qualquer combinação é válida. Repetir `--automate-cnis` gera erro de uso no `stderr` e encerra com código 2.
- O guia passo a passo (`guide_cnis`) e o seletor local de PDF (`cnis_summary` com `--pick-cnis` ou `--cnis-pdf`) continuam separados e funcionando sem alteração. Quando `--automate-cnis` está ativo, `cnis_automation` é o caminho principal do CNIS e `guide_cnis` permanece disponível como fallback manual.
- Pré-requisito: o `browse` (Anomaly Browse) precisa estar instalado no `PATH` do cliente MCP e conectado ao navegador. No instalador, `client print` e `client <claude|codex> --dry-run` funcionam mesmo sem `browse` no `PATH`, mas o registro real com `--automate-cnis` exige `browse` no `PATH`.
- Confirmação local de salários: `zenity` e um ambiente gráfico (`DISPLAY`, `WAYLAND_DISPLAY` ou `BROADWAY_DISPLAY` com valor) são necessários **só** para a opção com remunerações. Sem eles, esse clique não acontece e você baixa o extrato sozinho. As outras duas opções não precisam deles.
- Tempo limite do cliente: configure o timeout das chamadas MCP para **pelo menos 180 s** (cobrindo o pior caso de 6 passos em `resume` somado ao lançamento/abertura do navegador). Em chamadas comuns, uma retomada costuma levar menos de 10 s.
- Registro nos clientes pelo `install.sh`: `client claude` apenas registra em `--scope user` e não confia pastas automaticamente (rode `claude` na pasta para aceitar a confiança); `client codex --replace` recria `[mcp_servers.<nome>]` via `codex mcp remove` + `add` e descarta chaves manuais como `tool_timeout_sec` (o script avisa antes para que você adicione `tool_timeout_sec` de volta depois).

## Fluxo da ferramenta `cnis_automation`

A ferramenta aceita apenas três campos fixos e recusa qualquer campo desconhecido (`url`, `selector`, `script`, `tab` ou `path` são rejeitados):

- `action`: `start`, `resume`, `download`, `status` ou `stop`.
- `choice` (somente com `action: "download"`): `vinculos_contribuicoes`, `vinculos_contribuicoes_remuneracoes` ou `contribuicoes_ano_civil`.
- `salary_confirmed` (booleano, somente com `choice: "vinculos_contribuicoes_remuneracoes"`): exige `true` após concordância expressa do usuário. Mesmo com `true`, o clique só acontece depois do seu Sim numa confirmação local na sua tela (passo 5).

A resposta tem sempre cinco campos: `status`, `screen`, `download`, `acted` (booleano que indica se esta chamada clicou, digitou, abriu ou fechou algo no navegador) e `message` (mensagem fixa em português para o agente e o usuário).

### Passo a passo da jornada

1. **`start`**: se não houver sessão ativa, inicia o processo filho do `browse mcp`, abre `https://meu.inss.gov.br/` em uma janela visível e isolada do `govbr-mcp` e inicia a observação. Se já existir sessão ativa, comporta-se como `resume` e não abre uma segunda aba. A operação ocorre **somente com o usuário presente em navegador visível** (nunca headless ou desassistida).
2. **Entrada manual no gov.br (`sign_in_required`)**: quando a aba cai na tela de login (`sso.acesso.gov.br` ou botão de entrada do portal), a automação para e devolve `sign_in_required`. Somente você (humano) digita senha, código de segundo fator (2FA), resolve captcha/hCaptcha e confirma consentimento diretamente na janela visível controlada por você. Nenhum script lê, toca ou contorna telas de login ou captchas.
3. **`resume`**: depois que você conclui o login, o agente chama `resume`. A automação navega pelo portal (pelo atalho **Extrato de Contribuições (CNIS)** ou buscando `CNIS` no campo **Do que você precisa?**, seguido de **Baixar Documento**) até alcançar a tela com as três opções de extrato. Como os testes até aqui ocorreram apenas em portal sintético local, rótulos ou fluxos do portal real podem divergir e acionar parada segura (`unrecognized_screen` ou `ambiguous_control`).
4. **Escolha do extrato (`choice_required`)**: quando as três opções estão visíveis e únicas na tela, a automação devolve `choice_required`. O agente deve perguntar a você qual opção baixar e nunca escolher por conta própria:
   - `vinculos_contribuicoes`: "Vínculos e contribuições" serve para comprovar vínculos sem valores de salário.
   - `vinculos_contribuicoes_remuneracoes`: "Vínculos, contribuições e remunerações" inclui os valores de salário (remunerações).
   - `contribuicoes_ano_civil`: "Contribuições por Ano Civil (a partir de 11/2019)" mostra a visão anual das contribuições a partir de 11/2019.
   Se você já pediu sem ambiguidade um extrato sem valores de salário, o agente pode indicar `vinculos_contribuicoes` sem perguntar de novo.
   Para a opção com remunerações, o agente precisa primeiro dizer que ela inclui valores de salário e depois da sua concordância expressa enviar `salary_confirmed: true`. Nomear ou escolher a opção não basta. Sem esse campo como `true`, a chamada devolve `salary_confirmation_required` e não abre nem clica em nada.
5. **`download`**: confere se a tela de escolha está aberta e se o controle da opção escolhida é único. Para `vinculos_contribuicoes` e `contribuicoes_ano_civil`, registra o pedido e clica na opção. Para `vinculos_contribuicoes_remuneracoes`, antes de qualquer clique, o `govbr-mcp` abre na sua tela uma confirmação local (Zenity) com este texto:
   - Título: `govbr-mcp: confirmar extrato com salários`
   - Texto: "O agente pediu para baixar o extrato CNIS “Vínculos, contribuições e remunerações” na janela do Meu INSS aberta pelo govbr-mcp." / "Esse extrato inclui os valores de salário (remunerações) de cada vínculo." / "Só confirme se você quer baixar esses valores agora. Se você não responder, nada será baixado."
   - Botões: "Sim, baixar com salários" e "Não baixar" (o padrão é "Não baixar").

   A confirmação é pedida a cada chamada e nunca fica guardada. Depois do seu Sim, o `govbr-mcp` confere de novo a tela de escolha; se ela tiver mudado, não clica e devolve o status correspondente. Só o Sim dado por você libera o clique. Qualquer outra resposta do Zenity conta como não.

   | Resposta na confirmação | Status devolvido | Clique |
   |---|---|---|
   | Sim | segue para conferir a tela e clicar | sim |
   | Não, janela fechada, Esc ou 90 s sem resposta | `salary_consent_declined` | não |
   | Sem ambiente gráfico, sem Zenity ou falha do diálogo | `salary_consent_unavailable` | não |

   Se a confirmação não estiver disponível, você pode clicar sozinho em "Vínculos, contribuições e remunerações" na janela aberta pelo `govbr-mcp`. Nesse caso, o agente não chama `download` de novo.
6. **`stop`**: fecha o grupo de abas criado pelo `govbr-mcp` (incluindo eventuais popups abertos pelo clique) e encerra o processo filho do Browse. Repetir `stop` sem sessão ativa continua devolvendo `stopped` (`acted: false`). Quando o cliente MCP fecha a entrada padrão, o servidor também encerra a sessão automaticamente.

Para consultar o último estado conhecido da sessão sem acessar o navegador (`acted: false`), o agente pode chamar `action: "status"`.

## Limites de segurança e privacidade

- **Origens fixas.** A automação só atua em `https://meu.inss.gov.br` e reconhece `https://sso.acesso.gov.br` apenas como parada para entrada manual. Não existe parâmetro para abrir outro endereço, e qualquer desvio para outra origem bloqueia e interrompe a automação (`untrusted_origin`).
- **Janela e grupo isolados por processo.** A aba abre em janela própria (`newWindow: true`) com identificador e grupo vinculados ao PID do servidor (`govbr-mcp-cnis-<pid>`). O `govbr-mcp` nunca lista nem altera abas abertas por você, nunca fecha o relay compartilhado do Browse e só encerra o seu próprio processo filho.
- **Sem armazenamento de credenciais.** O servidor não lê senhas, não salva cookies em disco, não acessa chaveiros do sistema e não toca no DOM das telas de login.
- **Zero vazamento de conteúdo da página.** As respostas devolvem apenas os enums de estado (`status`, `screen`, `download`), `acted` e uma mensagem estática em português. Texto da página, DOM, URLs, títulos e logs do navegador nunca são devolvidos ao cliente nem gravados em `stderr`.
- **Parada imediata diante de incerteza.** Se um botão ou opção aparecer duplicado ou mudar durante a verificação (`ambiguous_control`), se a página não bater com nenhuma tela conhecida ou atingir o limite de 6 iterações por chamada (`unrecognized_screen`), se a sessão expirar (`session_expired`) ou se a aba sumir (`tab_lost`), a automação para sem repetir cliques nem tentar adivinhar a próxima tela.

## Limites institucionais e termos de uso

Esta seção registra o enquadramento verificado em fontes públicas oficiais (sem constituir parecer jurídico):

- **Sem autorização expressa de órgãos públicos.** Não há autorização expressa nem endosso de gov.br, INSS, Serpro ou Receita Federal para este projeto.
- **Ausência de proibição não equivale a permissão.** A política de privacidade do Meu INSS e os termos atuais do portal `www.gov.br/pt-br/termos-de-uso` não trazem cláusula explícita contra robôs, mas isso não significa permissão expressa. Os termos legados de aplicativo em `p2.appgovbr.estaleiro.serpro.gov.br/api/legal` (19/09/2021) exigem permissão expressa por escrito, e os termos da Conta gov.br (`cadastro.acesso.gov.br/termo-de-uso`) ainda não puderam ser lidos por serem SPA em JavaScript.
- **Serviços da Receita Federal (`cpf`, `fiscal`, `ir`) NÃO são automatizados.** O Termo de Uso da Receita Federal (§7.2.2–§7.2.4) veda ferramentas automáticas de coleta de dados sem autorização expressa, proíbe contornar autenticação ou procurações digitais e veda incorporação em WebView ou iframe; a IN RFB nº 2.320/2026 prevê bloqueio/sanções para sistemas automatizados não autorizados; além disso, consultas de CPF e certidão usam hCaptcha. Esses serviços ficam restritos a descoberta e link oficial.
- **Somente uso assistido em navegador visível.** Login humano, 2FA, captcha/hCaptcha e consentimento ficam exclusivamente com o usuário na própria janela visível. Operação desassistida (headless/background), polling ou monitoramento periódico, execução em lote, contorno de captcha e armazenamento ou repasse de credenciais, cookies ou tokens estão estritamente fora de escopo.
- **Validação apenas sintética até o momento.** Todo o fluxo de `cnis_automation` foi verificado apenas contra um portal sintético local (`e2e-portal` com Anomaly Browse 0.4.0) e aguarda verificação em produção por um titular no Meu INSS.

## Download observado vs. não verificado

Depois do clique em `download`, o `govbr-mcp` observa a aba por até 8 segundos procurando sinais de início de download:

- **`download_observed`** (`download: "observed"`): durante a janela de espera, o Browse capturou uma resposta com `content-disposition: attachment` ou `content-type: application/pdf`, ou o gancho temporário na página detectou um download de PDF (`blob:` ou `data:application/pdf`).
- **`download_requested_unverified`** (`download: "requested_unverified"`): o clique na opção foi executado, mas nenhum desses sinais apareceu no prazo. Isso não prova que falhou nem que deu certo. O agente pede para você conferir localmente, na lista de downloads do navegador ou na pasta de downloads, se o PDF chegou. Ele não afirma que o download foi concluído, não chama `download` de novo e não usa `stop` e `start` para tentar outra vez, porque o clique já foi feito. Se o PDF não estiver lá, você pode clicar na opção sozinho, na janela aberta pelo `govbr-mcp`.

Limites importantes do download:

- Nenhum dos dois status prova que o arquivo foi gravado em disco, nem atesta origem, titularidade ou autenticidade do PDF.
- O `govbr-mcp` não lê `~/Downloads` automaticamente. Para fazer a conferência opcional do arquivo baixado, inicie o servidor com `--pick-cnis` ou `--cnis-pdf` e use `cnis_summary`.
- O estado de download é persistente na sessão: uma vez disparado o clique (mesmo se a chamada for cancelada antes do fim), `download` não volta para `none`. Uma nova chamada de `download` devolve `download_already_requested` sem clicar novamente, evitando downloads duplicados.

## Tabela resumida dos status e solução de problemas

| Status | Quando acontece | O que fazer |
|---|---|---|
| `browser_unavailable` | O binário `browse` falta no `PATH`, o relay não está conectado ou a inicialização falhou. | Verifique a instalação e a conexão do Anomaly Browse no navegador e chame `start` de novo. |
| `busy` | Outra chamada de `cnis_automation` ainda está em andamento neste servidor. | Aguarde alguns segundos e chame `status` antes de tentar outra ação. |
| `timed_out` | Uma operação no navegador excedeu o prazo interno (sessão mantida). | Chame `status` para ver a tela atual; depois retome com `resume` ou confira a janela aberta. |
| `tab_lost` | A janela ou aba aberta pelo `govbr-mcp` foi fechada e a sessão foi limpa. | Chame `start` para abrir uma nova sessão, se quiser recomeçar. |
| `untrusted_origin` | A aba foi para fora das origens permitidas ou caiu em `about:blank` após bloqueio. | Confira a janela aberta manualmente. Não chame `resume` de forma automática. |
| `ambiguous_control` | Um controle esperado aparece mais de uma vez ou mudou entre a checagem e o clique. | Nada foi clicado. Chame `status`; se persistir, continue manualmente na janela aberta. |
| `unrecognized_screen` | Tela desconhecida no portal, conjunto incompleto de opções ou limite de 6 passos atingido. | Confira a janela do Meu INSS manualmente e avance por lá se precisar. |
| `session_expired` | A sessão já esteve autenticada antes, mas voltou para a tela de login do gov.br. | Entre de novo com sua conta gov.br na janela aberta e depois chame `resume`. |
| `salary_consent_declined` | Você respondeu Não na confirmação local de salários, fechou a janela ou o tempo acabou. Nada foi clicado. | Não peça de novo a opção com remunerações, a menos que você peça. Para um extrato sem valores de salário, a opção é "Vínculos e contribuições". |
| `salary_consent_unavailable` | A confirmação local não pôde abrir (sem ambiente gráfico, sem Zenity ou falha do diálogo). Nada foi clicado. | Se você quiser esse extrato, clique sozinho em "Vínculos, contribuições e remunerações" na janela aberta pelo `govbr-mcp`. Não chame `download`. |

Outros status possíveis no fluxo normal: `not_started` (falta chamar `start`), `invalid_request` (combinação inválida de `action`, `choice` e `salary_confirmed`), `sign_in_required`, `choice_required`, `salary_confirmation_required`, `salary_consent_declined`, `salary_consent_unavailable`, `choice_not_ready` (a tela de escolha não está aberta agora; chame `resume`), `download_observed`, `download_requested_unverified`, `download_already_requested`, `failed` (erro inesperado do navegador com sessão mantida; chame `status` ou reinicie com `stop` e `start`) e `stopped`.
