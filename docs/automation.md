# Automação do extrato CNIS (`--automate-cnis`)

Interface e runbook da ferramenta `cnis_automation`: parâmetros, resposta, fluxo, limites de segurança, limites institucionais, prazos, operação e lacunas para aceitação ao vivo.

> **Aviso.** O `govbr-mcp` é não oficial e não tem vínculo nem autorização expressa de gov.br, INSS, Serpro ou Receita Federal. A automação abaixo foi verificada contra um portal sintético local (com Anomaly Browse 0.4.0) e numa única execução supervisionada no Meu INSS real. O que essa execução cobriu e o que segue sem verificação ao vivo estão na [seção 7](#7-aceitação-ao-vivo). Você continua responsável pelo login humano em janela visível, pelas autorizações e pela conferência do documento baixado.

## 1. O que é, o que não é e como ativar

**É** uma automação opcional, local e de uma única jornada: abrir o Meu INSS em uma janela própria e visível do navegador controlada pelo Anomaly Browse (`browse mcp`), esperar você entrar no gov.br, achar o extrato CNIS, perguntar a você qual extrato quer, clicar na opção escolhida (com confirmação local em Zenity para a opção com salários) e dizer se o navegador sinalizou um download.

**Não é:**

- uma ferramenta de instruções. Para orientar o usuário passo a passo sem controlar o navegador, use `guide_cnis`;
- um leitor ou preenchedor de login. Senha, segundo fator (2FA), captcha/hCaptcha e consentimento ficam só com você;
- algo que escolhe o tipo de extrato por você;
- algo que abre endereços arbitrários, confere o PDF ou prova que o arquivo foi salvo.

**Sem a flag, nada muda.** `search_services`, `open_service` (com ou sem `--browse`), `guide_cnis`, `cnis_summary` com `--cnis-pdf` ou `--pick-cnis` funcionam como antes. Quando `--automate-cnis` está ativo, `cnis_automation` é o caminho principal do CNIS e `guide_cnis` permanece disponível como fallback manual. O seletor local de PDF (`--pick-cnis`) continua separado e opcional: a automação não usa esse PDF. Na etapa `login` do `guide_cnis`, o ponto de partida é o botão “Entrar com gov.br” e a conclusão é a tela “Do que você precisa?”. Os textos falam com você e chamam o assistente de “o agente”.

### Ativação e configuração do cliente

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

Regras da flag, dependências e instalador:

- `--automate-cnis` é independente de `--browse`, `--cnis-pdf` e `--pick-cnis`. Qualquer combinação é válida. Repetir `--automate-cnis` gera erro de uso no `stderr` e encerra com código 2.
- Pré-requisito: o `browse` (Anomaly Browse) precisa estar instalado no `PATH` do cliente MCP e conectado ao navegador (`browse status`). No instalador (`scripts/install.sh`), `client print` e `client <claude|codex> --dry-run` funcionam mesmo sem `browse` no `PATH`, mas o registro real com `--automate-cnis` exige `browse` no `PATH`.
- Confirmação local de salários: `zenity` e um ambiente gráfico (`DISPLAY`, `WAYLAND_DISPLAY` ou `BROADWAY_DISPLAY` com valor) são necessários **só** para a opção com remunerações. Sem eles, esse clique não acontece e você baixa o extrato sozinho. As outras duas opções não precisam deles.
- Tempo limite do cliente: configure o timeout das chamadas MCP para **pelo menos 180 s** (cobrindo o pior caso de `start` com 4 passos em `resume` somado ao lançamento/abertura do navegador, ou `download` com diálogo de confirmação). Em chamadas comuns, uma retomada costuma levar menos de 10 s.
- Registro nos clientes pelo `install.sh`: `client claude` apenas registra em `--scope user` e não confia pastas automaticamente (rode `claude` na pasta para aceitar a confiança); `client codex --replace` recria `[mcp_servers.<nome>]` via `codex mcp remove` + `add` e descarta chaves manuais como `tool_timeout_sec` (o script avisa antes para que você adicione `tool_timeout_sec` de volta depois).

## 2. Interface exata da ferramenta `cnis_automation`

### Parâmetros

A ferramenta aceita apenas três campos fixos e recusa qualquer campo desconhecido (`url`, `selector`, `script`, `tab`, `path` etc. são rejeitados pelo schema):

| Campo | Valores aceitos | Obrigatório | Regra |
|---|---|---|---|
| `action` | `start`, `resume`, `download`, `status`, `stop` | sim | Comece por `start`. |
| `choice` | `vinculos_contribuicoes`, `vinculos_contribuicoes_remuneracoes`, `contribuicoes_ano_civil` | só com `download` | `download` exige `choice`. |
| `salary_confirmed` | `true` ou `false` (padrão `false`) | não | Só vale com `choice: "vinculos_contribuicoes_remuneracoes"`. Use `true` apenas depois de concordância expressa do usuário. |

Os nomes das opções na tela são: “Vínculos e contribuições” (`vinculos_contribuicoes`), “Vínculos, contribuições e remunerações”, que inclui valores de salário (`vinculos_contribuicoes_remuneracoes`), e “Contribuições por Ano Civil (a partir de 11/2019)” (`contribuicoes_ano_civil`).

Combinações inválidas devolvem `invalid_request` sem nenhuma ação no navegador:

- `choice` com `action` diferente de `download`;
- `download` sem `choice`;
- `salary_confirmed` com uma opção que não seja a de remunerações.

Com `choice: "vinculos_contribuicoes_remuneracoes"` e sem `salary_confirmed: true`, a resposta é `salary_confirmation_required` e nada é aberto nem clicado.

### Resposta

Todas as respostas trazem os mesmos cinco campos:

| Campo | Valores | Significado |
|---|---|---|
| `status` | ver tabela dos 22 status abaixo | Situação desta chamada. |
| `screen` | `none`, `sign_in`, `portal_sign_in`, `home`, `cnis`, `choices`, `blank`, `untrusted`, `unknown` | Última classe de tela observada nesta sessão. `none` se nenhuma foi observada. |
| `download` | `none`, `requested_unverified`, `observed` | Situação do download nesta sessão (ou estado travado da escolha em `download_already_requested`). Em `stop`, mostra o download da sessão encerrada. |
| `acted` | `true` ou `false` | `true` só se esta chamada clicou, digitou, abriu ou fechou algo no navegador. |
| `message` | texto fixo em português | Mensagem estática escolhida pelo `status` e, em `stopped` e `cancelled`, também pelo `download`. Nunca contém dados da página. |

#### Valores de `screen` (9 valores)

- `none`: nenhuma tela observada nesta sessão.
- `sign_in`: página de entrada do gov.br (`sso.acesso.gov.br`). Não é lida.
- `portal_sign_in`: entrada do gov.br a partir do portal (botão “Entrar com gov.br”).
- `home`: página inicial do Meu INSS.
- `cnis`: página do extrato CNIS, com o botão “Baixar Documento”.
- `choices`: tela com as três opções de extrato, todas únicas.
- `blank`: aba em branco.
- `untrusted`: aba fora das origens permitidas.
- `unknown`: página do portal que não bate com nenhuma tela conhecida.

#### Valores de `download` (`DownloadState`, 3 valores)

- `none`: nenhum pedido de download confirmado para clique na sessão atual.
- `requested_unverified`: clique na opção executado, sem evidência de download observada no prazo de 6 s.
- `observed`: clique executado e navegador sinalizou início de download na janela de 6 s.

#### Valores de `status` (22 valores)

| Status | Quando acontece / significado |
|---|---|
| `not_started` | `resume` ou `download` sem sessão ativa. Falta `start`. |
| `browser_unavailable` | `browse` ausente, relay ou navegador desconectado, ou falha ao iniciar. Nenhuma sessão fica guardada. |
| `busy` | Outra ação que mexe no navegador (ou o diálogo Zenity de salários) está em andamento neste servidor. `status` não retorna `busy`. |
| `invalid_request` | Combinação inválida de `action`, `choice` e `salary_confirmed`. Nada foi feito. |
| `sign_in_required` | Login necessário. Você entra manualmente na janela aberta e depois o agente chama `resume`. |
| `session_expired` | A sessão já esteve autenticada antes (`c.entrar == 0` no portal) e voltou para a entrada do gov.br. Entre de novo e chame `resume`. |
| `choice_required` | As três opções estão visíveis e únicas. O agente lista e pergunta a você; nunca escolhe por conta própria. |
| `salary_confirmation_required` | Opção com remunerações sem `salary_confirmed: true`. Nada foi clicado. |
| `salary_consent_declined` | Você respondeu Não na confirmação local de salários (Zenity), fechou a janela ou o prazo de 90 s acabou. Nada foi clicado e a opção não fica travada. |
| `salary_consent_unavailable` | A confirmação local não pôde abrir (sem ambiente gráfico, sem Zenity ou falha do diálogo). Nada foi clicado e a opção não fica travada. |
| `choice_not_ready` | Pedido de `download`, mas a tela de escolha não está aberta agora. Nada foi clicado. Chame `resume`. |
| `download_observed` | Clicamos na opção e o navegador sinalizou um download na janela de 6 s. Não prova que o arquivo foi salvo. Só chame `stop` quando o usuário tiver o PDF ou pedir para encerrar. |
| `download_requested_unverified` | Clicamos na opção, mas não vimos sinal de download em 6 s. Confira os downloads do navegador e a janela do `govbr-mcp`, onde o PDF pode ter aberto num visualizador. Deixe essa janela aberta; só chame `stop` quando o usuário tiver o PDF ou pedir para encerrar. |
| `download_already_requested` | Um download já foi pedido nesta sessão, ou esta escolha já foi pedida numa sessão anterior deste processo. Nada foi clicado. Confira os downloads e a janela do `govbr-mcp`, onde o PDF pode ter aberto num visualizador. Deixe a janela aberta e não peça outro download. |
| `ambiguous_control` | Um controle esperado aparece mais de uma vez ou mudou entre a checagem e o clique. Nada foi clicado nele. |
| `unrecognized_screen` | Página do portal desconhecida, conjunto parcial de opções ou limite de 4 passos por chamada atingido. |
| `untrusted_origin` | A aba saiu das origens permitidas, ficou em branco após bloqueio, ou o próximo controle levaria para fora delas (nada foi clicado nele). `screen` é `untrusted` ou `blank`. |
| `tab_lost` | A janela ou aba aberta pelo `govbr-mcp` foi fechada e a sessão foi limpa. |
| `timed_out` | Uma operação no navegador passou do prazo. A sessão continua aberta; chame `resume` ou confira a janela. |
| `failed` | Erro inesperado do navegador. A sessão continua; chame `resume` ou reinicie com `stop` e `start`. |
| `stopped` | `stop` concluído (pediu ao navegador para fechar o grupo de abas e encerrou o processo filho do Browse). `download` traz o download da sessão encerrada, e `status` depois do stop devolve `stopped` com esse mesmo download. Repetir `stop` devolve `stopped` com `acted: false` e mantém o download. |
| `cancelled` | A chamada foi cancelada pelo cliente antes do fim. Nenhuma resposta é enviada para ela. A próxima chamada `status` devolve `cancelled` com a tela e o download registrados no cancelamento, até outra chamada atualizar a situação. A sessão e a janela continuam abertas; chame `resume`. `acted` é sempre `false` (não indica se houve clique antes do cancelamento). Se `download` não for `none`, o clique pode ter acontecido: não repita o download. |

### O que cada ação faz e chamadas repetidas

- **`start`**: se não há sessão ativa, inicia o `browse mcp`, abre `https://meu.inss.gov.br/` em uma janela própria do `govbr-mcp`, visível e separada das abas do usuário (`newWindow: true`, `keepOpen: true`) e executa o mesmo loop de `resume`. Se já há sessão com a aba aberta, comporta-se como `resume` e não abre uma segunda aba.
  - **Abertura interrompida (`opened: false`)**: se o `start` for cancelado antes de `tabs new` terminar, a sessão permanece registrada sem aba aberta (`opened: false`); o próximo `start` (ou `resume`) reabre a aba reutilizando o mesmo processo `browse mcp`.
  - **Timeout na abertura (`open()`)**: se `tabs new` / abertura da página exceder o prazo (`timed_out`), a sessão é **mantida** aberta para evitar deixar uma janela real órfã; chame `resume` ou confira a janela. Em falha de protocolo na abertura, o `govbr-mcp` fecha a aba (prazo de 2–3 s) e descarta a sessão; em `browser_unavailable` ou `tab_lost`, descarta a sessão imediatamente.
- **`resume`**: observa a tela atual e avança no máximo **4 passos por chamada** (`MAX_RESUME_STEPS = 4`). Em cada passo, observa a página e faz no máximo uma ação (clicar em “Extrato de Contribuições (CNIS)”, buscar `CNIS` no campo “Do que você precisa?” ou clicar em “Baixar Documento”). Cada alvo de navegação (atalho, busca, “Baixar Documento”) é clicado **no máximo uma vez por chamada** (trava por chamada). Para na primeira tela que precisa de você ou da sua escolha. Nunca escolhe o extrato. Se `session.download` já não for `none` na sessão atual, não navega de novo.
- **`download`**: exige `choice` (e `salary_confirmed: true` quando a escolha for `vinculos_contribuicoes_remuneracoes`). Confere a trava do processo **antes** de observar a página ou abrir o diálogo Zenity. Depois confirma que a tela `choices` está aberta e única, executa a confirmação local (se aplicável), registra o pedido, clica na opção escolhida e observa a aba por **6 s**.
  - **Trava dupla do `download`**:
    1. **Por sessão:** depois de um pedido clicado na sessão atual, qualquer outro `download` nessa mesma sessão devolve `download_already_requested`, mesmo para outra opção.
    2. **Por escolha, durante o processo:** a mesma `choice` não é clicada de novo enquanto o processo do `govbr-mcp` estiver vivo, mesmo depois de `stop`, de um novo `start`, de `tab_lost` ou de cancelamento durante o clique. **Uma escolha diferente, em sessão nova (após `stop` ou `tab_lost`), é permitida**, porque a recusa por trava de processo devolve `download_already_requested` sem contaminar `session.download` da nova sessão.
    3. **Quando a trava NÃO é gravada (ou é desfeita):** recusa (`salary_consent_declined`), indisponibilidade (`salary_consent_unavailable`), cancelamento do diálogo Zenity ou mudança de tela após o Zenity **nunca** gravam a trava. Após registrar a trava para o clique, ela só é desfeita quando há prova de que não houve clique: `ambiguous_control` (`NotUnique`), alvo que sairia das origens permitidas (`untrusted_origin` / `UntrustedTarget`) ou `WrongOrigin` antes do clique. Reiniciar o processo do `govbr-mcp` zera as travas em memória.
- **`status`**: lê o último snapshot conhecido da sessão **sem esperar a trava de outra chamada em andamento** e sem tocar no navegador (`acted: false`). Nunca retorna `busy`, inclusive enquanto outra chamada no navegador ou o diálogo local do Zenity (até 95 s) está aberto. Não reobserva o navegador; para reobservar após uma pausa ou cancelamento, use `resume`.
- **`stop`**: fecha o grupo de abas criado pelo `govbr-mcp` (a aba e eventuais pop-ups abertos pelo clique) e encerra o processo filho do `browse mcp` iniciado pelo servidor, apagando a sessão. Com sessão ativa, `acted` é `true` e `download` mostra o download da sessão encerrada (`none` se nada foi pedido). `status` depois do stop devolve `stopped` com esse download. Repetir `stop` sem sessão ativa devolve `stopped` com `acted: false` e o mesmo download. O aviso para não repetir o download só aparece quando um download foi pedido na sessão encerrada. Quando o cliente MCP fecha a entrada padrão (`stdin`), o servidor também encerra a sessão (ver limite em Prazos).

## 3. Passo a passo da jornada e confirmação local de salários

1. **`start`**: abre `https://meu.inss.gov.br/` numa janela própria do `govbr-mcp`, visível e separada das abas do usuário (nunca headless ou desassistida). A automação não vê nem usa uma aba que você já tenha aberto no Meu INSS; nessa janela nova, pode ser preciso entrar de novo. Se preferir seguir na sua própria aba, use `guide_cnis`. Se o portal pedir login, devolve `sign_in_required` (`screen: sign_in` ou `portal_sign_in`).
2. **Entrada manual no gov.br (`sign_in_required` / `session_expired`)**: quando a aba cai na tela de login (`sso.acesso.gov.br` ou botão “Entrar com gov.br”), a automação para. Somente você (humano) digita senha, código de segundo fator (2FA), resolve captcha/hCaptcha e confirma consentimento diretamente na janela visível controlada por você. Nenhum script lê, toca ou contorna telas de login ou captchas.
   - Em páginas públicas iniciais que mostram simultaneamente o atalho do CNIS e o botão “Entrar com gov.br”, a sessão ainda não é marcada como autenticada (`authenticated_seen` só é marcado quando `c.entrar == 0` junto ao conteúdo do portal), evitando falso `session_expired` no primeiro login.
   - Se a sessão já esteve autenticada e voltar para o login, o status é `session_expired`; entre de novo na janela e peça ao agente para chamar `resume`.
3. **`resume`**: depois que você conclui o login, o agente chama `resume`. A automação navega pelo portal (pelo atalho **Extrato de Contribuições (CNIS)** ou buscando `CNIS` no campo **Do que você precisa?**, seguido de **Baixar Documento**) até alcançar a tela com as três opções de extrato. O caminho de busca ainda não foi exercitado no portal real (veja a [seção 7](#7-aceitação-ao-vivo)), e rótulos ou fluxos do portal real podem divergir e acionar parada segura (`unrecognized_screen` ou `ambiguous_control`).
4. **`choice_required`**: quando as três opções estão visíveis e únicas na tela, a automação devolve `choice_required`. O agente deve perguntar a você qual opção baixar e nunca escolher por conta própria:
   - `vinculos_contribuicoes`: "Vínculos e contribuições" serve para comprovar vínculos sem valores de salário.
   - `vinculos_contribuicoes_remuneracoes`: "Vínculos, contribuições e remunerações" inclui os valores de salário (remunerações).
   - `contribuicoes_ano_civil`: "Contribuições por Ano Civil (a partir de 11/2019)" mostra a visão anual das contribuições a partir de 11/2019.
   Se você já pediu sem ambiguidade um extrato sem valores de salário, o agente pode indicar `vinculos_contribuicoes` sem perguntar de novo.
   Para a opção com remunerações, o agente precisa primeiro dizer que ela inclui valores de salário e depois da sua concordância expressa enviar `salary_confirmed: true`. Nomear ou escolher a opção não basta. Sem esse campo como `true`, a chamada devolve `salary_confirmation_required` e não abre nem clica em nada.
5. **`download`**: confere a trava do processo, verifica se a tela `choices` está aberta e se o controle da opção escolhida é único. Para `vinculos_contribuicoes` e `contribuicoes_ano_civil`, registra o pedido e clica na opção. Para `vinculos_contribuicoes_remuneracoes`, antes de qualquer clique, o `govbr-mcp` abre na sua tela uma confirmação local (Zenity) com este texto:
   - Título: `govbr-mcp: confirmar extrato com salários`
   - Texto: "O agente pediu para baixar o extrato CNIS “Vínculos, contribuições e remunerações” na janela do Meu INSS aberta pelo govbr-mcp." / "Esse extrato inclui os valores de salário (remunerações) de cada vínculo." / "Só confirme se você quer baixar esses valores agora. Se você não responder, nada será baixado."
   - Botões: "Sim, baixar com salários" e "Não baixar" (o padrão é "Não baixar").

   A confirmação é pedida a cada chamada e nunca fica guardada. Depois do seu Sim, o `govbr-mcp` confere de novo a tela de escolha; se ela tiver mudado, não clica, não grava a trava e devolve o status correspondente. Só o Sim dado por você libera o clique. Qualquer outra resposta do Zenity conta como não.

   | Resposta na confirmação | Status devolvido | Clique |
   |---|---|---|
   | Sim | segue para conferir a tela e clicar | sim |
   | Não, janela fechada, Esc ou 90 s sem resposta | `salary_consent_declined` | não |
   | Sem ambiente gráfico, sem Zenity ou falha do diálogo | `salary_consent_unavailable` | não |

   Se a confirmação não estiver disponível, você pode clicar sozinho em "Vínculos, contribuições e remunerações" na janela aberta pelo `govbr-mcp`. Nesse caso, o agente não chama `download` de novo.
6. **Download observado vs. não verificado (janela de 6 s)**:
   - **`download_observed`** (`download: "observed"`): dentro da janela de **6 s**, o Browse capturou uma resposta HTTP **2xx** com `content-disposition: attachment`, ou o gancho temporário na página detectou um download de PDF (`blob:` ou `data:application/pdf`). Respostas fora de `2xx` e visualizadores de PDF inline na própria aba (`content-type: application/pdf` sem `content-disposition: attachment`) **não** contam como `observed`.
   - **`download_requested_unverified`** (`download: "requested_unverified"`): o clique na opção foi executado, mas nenhum desses sinais apareceu em 6 s (pode ser download lento, PDF aberto inline na própria aba ou ausência de download). Isso não prova falha nem sucesso. O agente pede para você conferir localmente, na lista de downloads do navegador, na pasta de downloads ou na janela do `govbr-mcp`, se o PDF chegou. Nessa janela, o PDF pode ter aberto num visualizador; nesse caso, você salva o arquivo por ali. Ele não afirma que o download foi concluído, não chama `download` de novo e não usa `stop` e `start` para tentar outra vez, porque o clique já foi feito. Se o PDF não estiver em nenhum desses lugares, você pode clicar na opção sozinho, na janela aberta pelo `govbr-mcp`. Deixe essa janela aberta: o agente só chama `stop` quando você disser que já tem o PDF ou pedir para encerrar.

   Limites importantes do download:
   - Nenhum dos dois status prova que o arquivo foi gravado em disco, nem atesta origem, titularidade ou autenticidade do PDF.
   - O `govbr-mcp` nunca lê `~/Downloads` automaticamente. Para a conferência opcional do arquivo baixado, inicie o servidor com `--pick-cnis` ou `--cnis-pdf` e use `cnis_summary`.
7. **`stop`**: fecha o grupo de abas criado pelo `govbr-mcp` e encerra o processo filho do Browse. Chame `stop` quando você tiver o PDF ou pedir para encerrar; antes disso, deixe a janela aberta para você conferir ou clicar sozinho.

## 4. Limites de segurança, privacidade e prazos

- **Origens fixas.** Só `https://meu.inss.gov.br` (portal) e `https://sso.acesso.gov.br` (parada para login manual) são permitidas em `allowedOrigins`. Não existe parâmetro para abrir outro endereço, e qualquer desvio para outra origem bloqueia e interrompe a automação (`untrusted_origin`).
- **Guarda pré-clique de destino e limpeza `try/finally`.** Antes de clicar ou buscar (atalho, busca no campo “Do que você precisa?”, “Baixar Documento” e opção de escolha), o script inspeciona o destino de `a[href]`, `area[href]`, `formaction` (inclusive em controles `<label>` e `<button>` associados) e `form.action`, resolvendo caminhos relativos contra `document.baseURI`. Placeholders inertes de SPA como `javascript:void(0)` e `javascript:;` são permitidos; URLs `javascript:` ativas ou destinos para fora das origens permitidas são bloqueados **antes** do clique (`untrusted_target` -> `untrusted_origin` com `screen: untrusted`, `acted: false` no `download` e liberação da trava da escolha). Captura de rede do Browse e ganchos temporários no DOM (`URL.createObjectURL`, `HTMLAnchorElement.prototype.click`, atributo marcador de alvo) são sempre restaurados em blocos `try { ... } finally { ... }`.
- **Limite conhecido (redirecionamento da própria página / JavaScript).** Um redirecionamento iniciado pela própria página sem clique nosso, ou uma navegação disparada por JavaScript, não passa pela verificação prévia de destino e pode disparar uma requisição à origem externa antes de o Browse interromper a navegação. Nesse caso, o motor devolve `untrusted_origin` (`screen: untrusted`) e a aba não permanece na origem externa.
- **Janela e grupo isolados por processo.** A aba abre em janela própria (`newWindow: true`, `keepOpen: true`) com identificador e grupo vinculados ao PID do servidor (`govbr-mcp-cnis-<pid>`), sem usar `handoff()`. O `govbr-mcp` nunca lista nem altera abas abertas por você, nunca fecha o relay compartilhado do Browse e só encerra o seu próprio processo filho.
- **Sem leitura em telas de login e sem armazenamento de credenciais.** Cada leitura de página confere a origem primeiro, tanto no `govbr-mcp` quanto dentro de `page.evaluate`. O servidor não lê senhas, não salva cookies em disco, não acessa chaveiros do sistema e não toca no DOM das telas de login.
- **Zero vazamento de conteúdo da página e isolamento de erros.** As respostas devolvem apenas os enums de estado (`status`, `screen`, `download`), `acted` e uma mensagem estática em português. Texto da página, DOM, URLs, títulos e logs do navegador nunca são devolvidos ao cliente nem gravados em `stderr`. A detecção de erros do Browse (`tab_lost`, `timed_out`, `busy`, `blocked navigate`) analisa somente a linha de erro do próprio Browse com `tab_id` escopado, ignorando linhas `Console:` ou `Page:` emitidas pela página.
- **Parada imediata diante de incerteza.** Se um controle aparecer duplicado ou mudar durante a verificação (`ambiguous_control`), se a página não bater com nenhuma tela conhecida ou atingir o limite de 4 passos por chamada (`unrecognized_screen`), se a sessão expirar (`session_expired`) ou se a aba sumir (`tab_lost`), a automação para sem repetir cliques nem tentar adivinhar a próxima tela.
- **Contagem de controles.** A automação conta apenas controles interativos: botões, links, papéis ARIA de controle, elementos focáveis (`tabindex` não negativo) e rótulos ligados a um controle. Um rótulo solto conta pelo controle que o contém. Um título ou breadcrumb com o mesmo texto e sem controle em volta fica fora da contagem.

### Prazos

| Operação | Prazo |
|---|---|
| Iniciar `browse mcp` e concluir `initialize` | 20 s |
| Abrir a aba (`tabs new`) | 20 s |
| Script `observe` | 8 s de script + 3 s de folga no `govbr-mcp` (11 s) |
| Script de clique ou busca | 12 s de script + 3 s de folga (15 s) |
| Script de escolha (clique e observação de 6 s) | 15 s de script + 3 s de folga (18 s) |
| Fechar a aba (`tabs close`) | 2 s |
| Encerramento no fim da entrada (`stdin` fechado) | 3 s no total |

Pior caso de `start` (com launch, open e 4 passos): `20 + 20 + 4 × (11 + 15) = 144 s`. Pior caso de `resume` (sem launch nem open): `4 × (11 + 15) = 104 s`. Pior caso de `download`: `11 + 18 = 29 s` (ou até `11 + 95 + 18 = 124 s` com o diálogo Zenity de 90 s + 5 s na opção de remunerações).

Configure o tempo limite de chamada do cliente MCP em **pelo menos 180 s**.

- **Cancelamento pelo cliente.** Cancelar uma chamada no cliente é seguro: a sessão e a janela do navegador continuam abertas, e nenhuma resposta tardia é enviada para a chamada cancelada. A próxima chamada `status` devolve `cancelled` (com `acted: false`), com a tela e o download registrados no cancelamento, até outra chamada atualizar a situação. Depois, chame `resume` para reobservar a tela atual antes de agir. Se `download` não for `none`, não repita o download.
- **Uma chamada por vez.** Ações que mexem no navegador retornam `busy` enquanto outra chamada roda; `action: "status"` nunca espera e nunca retorna `busy`.
- **Encerramento no fim de `stdin`.** Quando o cliente fecha a entrada padrão, o servidor tenta fechar o grupo de abas do `govbr-mcp` (limite de 3 s). Ressalva: se outra chamada estiver segurando a trava da sessão naquele exato momento, o fechamento do grupo de abas no encerramento é pulado e a janela pode permanecer aberta no navegador.

## 5. Limites institucionais e termos de uso

Esta seção registra o enquadramento verificado em fontes públicas oficiais (sem constituir parecer jurídico):

- **Sem autorização expressa de órgãos públicos.** Não há autorização expressa nem endosso de gov.br, INSS, Serpro ou Receita Federal para este projeto.
- **Ausência de proibição não equivale a permissão.** Nos termos atuais lidos em 14/12/2026, nada trata de robôs ou automação: o Termo de Uso do portal `www.gov.br/pt-br/termos-de-uso` (atualizado em 10/11/2025), os Termos de Uso da Conta gov.br em `cadastro.acesso.gov.br/termo-de-uso` (versão 4.1, de 03/11/2025, que valem só para a Identidade Digital e remetem às regras de cada serviço acessado) e a Política de Privacidade do Meu INSS (atualizada em 23/05/2023; o Meu INSS não publica termo de uso próprio). Silêncio não é permissão expressa. Os termos legados do aplicativo gov.br, ainda publicados em `p2.appgovbr.estaleiro.serpro.gov.br/api/legal` (19/09/2021), proíbem no §6 o uso de “robôs […] ferramenta, programa, algoritmo ou método coletor/extrator de dados automático para acessar, adquirir, copiar ou monitorar o gov.br, sem permissão expressa por escrito”. Não se sabe se esse texto ainda vale. Se valer, ele alcança a automação do `govbr-mcp`, que não tem essa permissão; por isso a automação é opt-in e fica fora do modo padrão.
- **Serviços da Receita Federal (`cpf`, `fiscal`, `ir`) NÃO são automatizados.** O Termo de Uso da Receita Federal (§7.2.2–§7.2.4) veda ferramentas automáticas de coleta de dados sem autorização expressa, proíbe contornar autenticação ou procurações digitais e veda incorporação em WebView ou iframe; a IN RFB nº 2.320/2026 prevê bloqueio/sanções para sistemas automatizados não autorizados; além disso, consultas de CPF e certidão usam hCaptcha. Esses serviços ficam restritos a descoberta e link oficial.
- **Somente uso assistido em navegador visível.** Login humano, 2FA, captcha/hCaptcha e consentimento ficam exclusivamente com o usuário na própria janela visível. Operação desassistida (headless/background), polling ou monitoramento periódico, execução em lote, contorno de captcha e armazenamento ou repasse de credenciais, cookies ou tokens estão estritamente fora de escopo.
- **Validação ao vivo limitada.** Além do portal sintético local (`e2e-portal` com Anomaly Browse 0.4.0), o fluxo foi verificado no Meu INSS real em 14/12/2026, na conta do titular, com um único extrato `vinculos_contribuicoes` (veja a [seção 7](#7-aceitação-ao-vivo)). As opções `vinculos_contribuicoes_remuneracoes` e `contribuicoes_ano_civil`, o caminho de busca e outros meios de entrada ainda não foram verificados ao vivo.

## 6. Runbook do operador

### Pré-requisitos

1. O Anomaly Browse está instalado e o comando `browse` está no `PATH` do ambiente em que o cliente MCP inicia o `govbr-mcp`.
2. O navegador está conectado ao Browse. Confira rodando você mesmo:

   ```bash
   browse status
   ```

   A saída deve mostrar o relay ativo e um navegador conectado. Se não mostrar, `start` devolve `browser_unavailable`.
3. Você tem uma conta gov.br válida para entrar manualmente. O `govbr-mcp` não guarda essa conta.
4. Para baixar a opção com remunerações (`vinculos_contribuicoes_remuneracoes`), `zenity` e uma sessão gráfica (`DISPLAY`, `WAYLAND_DISPLAY` ou `BROADWAY_DISPLAY`) precisam estar disponíveis.

### Solução de problemas

| Status | Quando acontece | O que fazer |
|---|---|---|
| `browser_unavailable` | `browse` ausente no `PATH`, relay/navegador desconectado ou falha ao iniciar. | Confira `browse status` e a conexão do navegador; depois chame `start` de novo. |
| `not_started` | `resume` ou `download` sem sessão ativa. | Chame `start`. |
| `busy` | Outra ação que mexe no navegador (ou Zenity) está em andamento neste servidor. | Chame `status` para ler o último estado sem bloquear, espere terminar e depois chame `resume`. |
| `timed_out`, `failed`, `ambiguous_control`, `choice_not_ready` | Prazo excedido, erro inesperado, controle duplicado/alterado ou tela errada. A sessão continua aberta. | Chame `resume` para reobservar a tela atual; se `failed` persistir, confira a janela ou reinicie com `stop` e `start`. |
| `cancelled` | Chamada cancelada pelo cliente antes do fim. A sessão continua aberta. | Chame `status` para ver o registro do cancelamento e depois `resume` para reobservar a tela. Se `download` não for `none`, não repita o download. |
| `tab_lost` | A janela ou aba aberta pelo `govbr-mcp` foi fechada e a sessão foi limpa. | Chame `start` para abrir uma nova sessão, se quiser recomeçar. |
| `untrusted_origin` | A aba saiu das origens permitidas, ficou `blank` após bloqueio ou o próximo controle levaria para fora delas (sem clicar). | Confira a janela aberta manualmente. Chame `resume` só depois de voltar ao Meu INSS; se preferir parar, chame `stop`. |
| `unrecognized_screen` | Tela desconhecida no portal, conjunto incompleto de opções ou limite de 4 passos atingido. | Confira a janela do Meu INSS; se você avançou manualmente até as opções, chame `resume`. |
| `sign_in_required`, `session_expired` | Login necessário no primeiro acesso ou após expiração da sessão autenticada. | Entre com sua conta gov.br na janela aberta e depois chame `resume`. |
| `choice_required` | As três opções de extrato estão visíveis e únicas. | Pergunte ao usuário qual extrato baixar e chame `download`. |
| `salary_confirmation_required` | Opção com remunerações pedida sem `salary_confirmed: true`. | Explique que inclui valores de salário e só envie `salary_confirmed: true` após concordância expressa do usuário. |
| `salary_consent_declined` | Usuário respondeu Não no Zenity, fechou o diálogo ou expirou o prazo de 90 s. Nada foi clicado. | Não insista na opção com remunerações, a menos que o usuário peça de novo. Para extrato sem salários, use `vinculos_contribuicoes`. |
| `salary_consent_unavailable` | Diálogo Zenity indisponível (sem ambiente gráfico, sem Zenity ou falha ao abrir). Nada foi clicado. | Se quiser esse extrato, clique manualmente em “Vínculos, contribuições e remunerações” na janela aberta pelo `govbr-mcp`. Não chame `download`. |
| `download_observed`, `download_requested_unverified` | Clique executado; com ou sem sinal de download nos 6 s. | Não repita o clique. Peça ao usuário para conferir os downloads do navegador e a janela do `govbr-mcp` (o PDF pode ter aberto num visualizador). Deixe a janela aberta até ele ter o PDF. |
| `download_already_requested` | Um download já pedido nesta sessão, ou escolha já pedida numa sessão anterior deste processo. | Não clique de novo. Peça ao usuário para conferir os downloads e a janela do `govbr-mcp`; deixe-a aberta. Para outra escolha, use uma nova sessão (`stop` e `start`). |
| `stopped` | Sessão encerrada via `stop`. `download` mostra o download dessa sessão. | Se `download` não for `none`, não repita esse download. Para iniciar outra jornada, chame `start` (só se o usuário pedir um novo extrato). |
| `invalid_request` | Combinação inválida de `action`, `choice` e `salary_confirmed`. | Corrija os parâmetros. Nada foi feito. |

### Suítes de teste automatizadas

- Camada stub e stdio (sem navegador real): `cargo test --locked --lib automation` e `cargo test --locked --test automation_stdio`.
- Camada real com Anomaly Browse contra o portal sintético local (`127.0.0.1` / `localhost`, sem acessar o gov.br): `cargo test --locked --features e2e-portal --test automation_e2e -- --ignored --test-threads=1` (exige `browse status` conectado).

## 7. Aceitação ao vivo

Verificado no Meu INSS real em 14 de dezembro de 2026, na conta do titular, com a janela visível e um único extrato `vinculos_contribuicoes`:

- **Rótulos e DOM.** “Entrar com gov.br”, “Extrato de Contribuições (CNIS)”, “Baixar Documento” e as três opções batem com o portal. A página do CNIS repete o rótulo do atalho num breadcrumb e num título, que ficam fora da contagem de controles. O campo “Do que você precisa?” existe na página inicial, mas o caminho de busca não foi exercitado.
- **“Baixar Documento”.** Só abre o diálogo de opções na própria aba. Nenhum download começa sozinho.
- **Login.** CPF, senha e verificação em duas etapas ficaram todos em `sso.acesso.gov.br`. Se o gov.br usar outro host, a automação para com `untrusted_origin` (falha fechada).
- **Download.** A opção gera o PDF por uma URL `blob:` da própria origem do portal, em cerca de 2 s, dentro da janela de 6 s. O `govbr-mcp` devolve `download_observed`.
- **Janela e `stop`.** A sessão abre numa janela própria, sem pop-ups, e `stop` a fecha.

Seguem sem verificação ao vivo: o caminho de busca, os meios de entrada por banco, QR code e certificado digital, e as opções `vinculos_contribuicoes_remuneracoes` e `contribuicoes_ano_civil`.
