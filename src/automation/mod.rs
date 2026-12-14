//! Automação opcional da jornada CNIS no Meu INSS, ativada por `--automate-cnis`.
//!
//! O motor (`Automation`) guarda uma sessão por processo e dirige o navegador só
//! pelo trait `Driver`. Os scripts fixos ficam em `scripts`; o cliente do Browse em `browser`.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

mod browser;
mod scripts;
#[cfg(test)]
mod tests;

use browser::BrowseDriver;
use scripts::{ClickOutcome, Counts, Destinations, Observation, Origin, Script, Target};

use crate::consent::{SalaryConsent, Zenity};

/// Ação pedida ao `cnis_automation`.
#[derive(Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Abre o Meu INSS numa janela própria do govbr-mcp, separada das abas do usuário, e avança até onde for possível.
    Start,
    /// Continua a partir da tela atual, depois de o usuário entrar ou conferir algo.
    Resume,
    /// Clica na opção de extrato escolhida pelo usuário. Exige choice.
    Download,
    /// Mostra a última situação conhecida, sem tocar no navegador.
    Status,
    /// Fecha a aba aberta pelo govbr-mcp e encerra a sessão.
    Stop,
}

/// Opção do extrato CNIS escolhida pelo usuário. Nunca escolha por ele.
#[derive(Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// “Vínculos e contribuições”.
    VinculosContribuicoes,
    /// “Vínculos, contribuições e remunerações” (inclui valores de salário).
    VinculosContribuicoesRemuneracoes,
    /// “Contribuições por Ano Civil (a partir de 11/2019)”.
    ContribuicoesAnoCivil,
}

/// Parâmetros do `cnis_automation`. Nenhum campo aceita URL, seletor, script, aba ou caminho.
#[derive(Deserialize, JsonSchema, Debug)]
#[serde(deny_unknown_fields)]
pub struct AutomationParams {
    /// Ação: start, resume, download, status ou stop. Comece por start.
    pub action: Action,
    /// Opção de extrato escolhida pelo usuário. Só vale com action download.
    #[serde(default)]
    pub choice: Option<Choice>,
    /// true somente depois que o usuário, já informado de que a opção inclui valores de salário, concordou expressamente em baixá-los; escolher ou nomear a opção não basta. Mesmo com true, o clique só acontece depois do Sim do usuário numa confirmação local na tela dele. Só vale com a opção de remunerações.
    #[serde(default)]
    pub salary_confirmed: bool,
}

/// Resposta do `cnis_automation`.
#[derive(Serialize, JsonSchema, Debug, PartialEq, Eq)]
pub struct AutomationResult {
    /// Situação desta chamada.
    pub status: Status,
    /// Última classe de tela observada nesta sessão.
    pub screen: Screen,
    /// Situação do download nesta sessão; em stop, na sessão encerrada.
    pub download: DownloadState,
    /// true somente se esta chamada clicou, digitou, abriu ou fechou algo no navegador.
    pub acted: bool,
    /// Texto fixo em português, escolhido só pela situação e pelo estado do download. Nunca contém dados da página.
    pub message: &'static str,
}

/// Classe da última tela observada.
#[derive(Serialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    /// Nenhuma tela observada nesta sessão.
    None,
    /// Página de entrada do gov.br.
    SignIn,
    /// Entrada do gov.br a partir do portal.
    PortalSignIn,
    /// Página inicial do Meu INSS.
    Home,
    /// Página do extrato CNIS.
    Cnis,
    /// Tela com as três opções de extrato.
    Choices,
    /// Aba em branco.
    Blank,
    /// Origem fora da lista permitida.
    Untrusted,
    /// Página do portal que não bate com nenhuma tela conhecida.
    Unknown,
}

/// Situação do download na sessão atual; não volta a none dentro da mesma sessão. Em stop, mostra o que foi pedido na sessão encerrada. Uma nova sessão começa em none, mas uma opção já pedida desde que o govbr-mcp foi iniciado não é clicada de novo (download_already_requested).
#[derive(Serialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    /// Nenhum download pedido nesta sessão.
    None,
    /// Clicamos na opção, mas não vimos o download acontecer.
    RequestedUnverified,
    /// O navegador informou um download.
    Observed,
}

/// Situação de cada chamada. Cada valor tem uma mensagem fixa em `message`.
#[derive(Serialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// resume ou download sem sessão.
    NotStarted,
    /// Browse ausente, relay ou navegador desconectado, ou falha ao iniciar.
    BrowserUnavailable,
    /// Outra chamada do cnis_automation está em andamento.
    Busy,
    /// Parâmetros inválidos. Nada foi feito no navegador.
    InvalidRequest,
    /// Login necessário: o usuário entra na aba aberta e depois chama resume.
    SignInRequired,
    /// A sessão do Meu INSS expirou: o usuário entra de novo e depois chama resume.
    SessionExpired,
    /// As três opções estão visíveis: o agente pergunta ao usuário e não escolhe.
    ChoiceRequired,
    /// Opção com remunerações sem salary_confirmed=true. Nada foi clicado.
    SalaryConfirmationRequired,
    /// O usuário recusou, fechou ou deixou expirar a confirmação local de salários. Nada foi clicado.
    SalaryConsentDeclined,
    /// A confirmação local de salários não pôde ser aberta. Nada foi clicado; o usuário pode clicar sozinho.
    SalaryConsentUnavailable,
    /// Download pedido, mas a tela de escolha não está aberta agora. Nada foi clicado.
    ChoiceNotReady,
    /// Clicamos na opção e o Browse informou um download.
    DownloadObserved,
    /// Clicamos na opção, mas não vimos o download dentro do prazo.
    DownloadRequestedUnverified,
    /// Um download já foi pedido nesta sessão, ou esta opção já foi pedida numa sessão anterior deste processo. Nada foi clicado.
    DownloadAlreadyRequested,
    /// Um controle necessário aparece mais de uma vez, ou mudou entre a checagem e o clique.
    AmbiguousControl,
    /// Tela desconhecida, conjunto parcial de opções ou limite de passos atingido.
    UnrecognizedScreen,
    /// A aba saiu das origens permitidas.
    UntrustedOrigin,
    /// A aba aberta pelo govbr-mcp foi fechada. A sessão foi encerrada.
    TabLost,
    /// Uma operação no navegador excedeu o prazo. A sessão continua.
    TimedOut,
    /// Outro erro do navegador. A sessão continua.
    Failed,
    /// Automação encerrada. Repetir stop não faz nada.
    Stopped,
    /// O cliente cancelou a chamada antes de terminar. A sessão continua como estava; action status mostra cancelled até outra chamada atualizar a situação.
    Cancelled,
}

/// Mensagem fixa de cada situação. Diz ao agente o que contar ao usuário e o próximo passo.
pub fn message(status: Status) -> &'static str {
    match status {
        Status::NotStarted => {
            "A automação ainda não começou. Chame cnis_automation com action start para abrir o Meu INSS na janela do govbr-mcp."
        }
        Status::BrowserUnavailable => {
            "Não foi possível usar o navegador para a automação. Peça ao usuário para conferir se o Anomaly Browse está instalado e conectado; depois chame action start de novo."
        }
        Status::Busy => {
            "Outra chamada da automação ainda está em andamento. Chame action status para conferir a última etapa sem esperar ou, quando ela terminar, chame action resume para ver a tela atual. Não repita cliques."
        }
        Status::InvalidRequest => {
            "Pedido inválido: choice só vale com action download, e download exige choice; salary_confirmed só vale com a opção de remunerações. Corrija os parâmetros. Nada foi clicado."
        }
        Status::SignInRequired => {
            "Entre com a sua conta gov.br na janela do Meu INSS aberta pelo govbr-mcp. Senha, código, captcha e consentimento ficam só com você: o govbr-mcp não lê essa tela. Quando terminar, chame cnis_automation com action resume."
        }
        Status::SessionExpired => {
            "A sessão do Meu INSS expirou. Peça ao usuário para entrar de novo com a conta gov.br na janela aberta pelo govbr-mcp. Quando ele terminar, chame cnis_automation com action resume."
        }
        Status::ChoiceRequired => {
            "Chegou à tela de escolha do extrato CNIS. As três opções: “Vínculos e contribuições” (vinculos_contribuicoes) serve para comprovar vínculos sem valores de salário; “Vínculos, contribuições e remunerações” (vinculos_contribuicoes_remuneracoes) inclui os valores de salário (remunerações); “Contribuições por Ano Civil (a partir de 11/2019)” (contribuicoes_ano_civil) mostra a visão anual das contribuições a partir de 11/2019. Se o usuário já pediu sem ambiguidade um extrato sem valores de salário, essa é a escolha dele: chame action download com vinculos_contribuicoes, sem pedir outra confirmação. Se não, explique as três opções e pergunte qual ele quer; nunca escolha por ele. Para a opção com remunerações, explique que ela inclui valores de salário e só passe salary_confirmed=true depois da concordância expressa dele; o clique ainda depende do Sim dele numa confirmação local."
        }
        Status::SalaryConfirmationRequired => {
            "A opção “Vínculos, contribuições e remunerações” inclui os valores de salário (remunerações) de cada vínculo. Nada foi clicado. Explique isso ao usuário e pergunte se ele concorda em baixar esses valores. Escolher ou nomear a opção não é concordância. Se ele concordar expressamente, chame action download de novo com salary_confirmed=true: o govbr-mcp abrirá na tela dele uma confirmação local (Sim ou Não), e só o Sim dado por ele nessa janela libera o clique."
        }
        Status::SalaryConsentDeclined => {
            "O usuário não confirmou na janela local (respondeu Não, fechou a janela ou o tempo acabou). Nada foi clicado. Não pergunte de novo nem peça outra vez a opção com remunerações, a menos que o próprio usuário peça. Se ele quiser um extrato sem valores de salário, a opção é “Vínculos e contribuições”."
        }
        Status::SalaryConsentUnavailable => {
            "Não foi possível abrir a confirmação local na tela do usuário (sem ambiente gráfico, sem Zenity ou falha do diálogo). Nada foi clicado: o govbr-mcp não clica na opção com remunerações sem essa confirmação. Se o usuário quiser esse extrato, ele mesmo pode clicar em “Vínculos, contribuições e remunerações” na janela aberta pelo govbr-mcp. Deixe a janela aberta até ele terminar e, depois disso, não chame action download."
        }
        Status::ChoiceNotReady => {
            "A tela de escolha do extrato não está aberta agora. Nada foi clicado. Chame cnis_automation com action resume para chegar até ela e, depois, action download."
        }
        Status::DownloadObserved => {
            "O navegador informou um download depois do clique na opção escolhida. Isso não prova que o arquivo foi salvo, nem de onde veio, quem é o titular ou se é autêntico. Diga isso ao usuário. Se cnis_summary estiver disponível, ele pode ser usado como conferência opcional do PDF. Só chame action stop quando o usuário disser que já tem o PDF ou pedir para encerrar."
        }
        Status::DownloadRequestedUnverified => {
            "O govbr-mcp clicou na opção escolhida, mas não viu o download acontecer. Isso não prova que falhou nem que deu certo. Peça ao usuário para conferir se o PDF chegou: na lista de downloads do navegador, na pasta de downloads ou na própria janela aberta pelo govbr-mcp, onde o PDF pode ter aberto num visualizador; nesse caso, ele salva o arquivo por ali. Não diga que o download foi concluído. Não chame action download de novo nem use stop e start para tentar outra vez: o clique já foi feito. Se o PDF não estiver em nenhum desses lugares, o próprio usuário pode clicar na opção na janela aberta pelo govbr-mcp. Deixe essa janela aberta: só chame action stop quando o usuário disser que já tem o PDF ou pedir para encerrar."
        }
        Status::DownloadAlreadyRequested => {
            "Um download já foi pedido nesta sessão, ou esta opção já foi pedida numa sessão anterior deste processo do govbr-mcp. Nada foi clicado de novo. Peça ao usuário para conferir os downloads do navegador e a janela aberta pelo govbr-mcp, onde o PDF pode ter aberto num visualizador. Não peça outro download nem use stop e start para repetir o clique. Se o PDF não estiver lá, o próprio usuário pode clicar na opção na janela aberta pelo govbr-mcp; deixe essa janela aberta até ele terminar."
        }
        Status::AmbiguousControl => {
            "Um controle necessário aparece mais de uma vez na página, ou mudou durante a verificação. O govbr-mcp não clicou nesse controle. Chame cnis_automation com action resume para ver a tela atual; se persistir, peça ao usuário para seguir manualmente na janela aberta pelo govbr-mcp."
        }
        Status::UnrecognizedScreen => {
            "A página do Meu INSS não é uma das telas conhecidas, ou o govbr-mcp atingiu o limite de passos. Peça ao usuário para conferir a janela aberta pelo govbr-mcp e seguir manualmente, se precisar. Não tente adivinhar a próxima tela."
        }
        Status::UntrustedOrigin => {
            "A janela foi levada para uma página fora do Meu INSS e da entrada do gov.br, ou o próximo controle levaria para fora dessas páginas; nesse caso o govbr-mcp não clicou. Nada mais é feito automaticamente. Depois que o usuário voltar ao Meu INSS na janela aberta pelo govbr-mcp, chame cnis_automation com action resume; se ele preferir parar, chame action stop. Não chame resume por conta própria."
        }
        Status::TabLost => {
            "A janela aberta pelo govbr-mcp foi fechada e a sessão foi encerrada. Para recomeçar, chame cnis_automation com action start."
        }
        Status::TimedOut => {
            "Uma operação no navegador demorou demais. A sessão continua aberta. Chame cnis_automation com action resume para ver a tela atual, antes de qualquer nova ação."
        }
        Status::Failed => {
            "O navegador devolveu um erro inesperado. A sessão continua aberta. Chame cnis_automation com action resume para ver a tela atual; se o erro voltar, peça ao usuário para conferir o navegador e, se preciso, chame action stop e depois action start."
        }
        Status::Stopped => {
            "A automação foi encerrada. O govbr-mcp pediu ao navegador para fechar a janela aberta por ele. Nenhum download foi pedido nesta sessão. Chame action start só se o usuário pedir para recomeçar."
        }
        Status::Cancelled => {
            "A última chamada foi cancelada pelo cliente antes de terminar. Nenhum download foi pedido nesta sessão; o navegador pode ter mudado e nada foi fechado. Conte isso ao usuário. Para continuar, chame action resume para ver a tela atual; para encerrar, chame action stop."
        }
    }
}

/// Mensagem da chamada: a de `message`, trocada quando a sessão encerrada ou cancelada já pediu um download.
fn message_for(status: Status, download: DownloadState) -> &'static str {
    let pedido = download != DownloadState::None;
    match status {
        Status::Stopped if pedido => {
            "A automação foi encerrada. O govbr-mcp pediu ao navegador para fechar a janela aberta por ele. O campo download mostra o que foi pedido na sessão encerrada; isso não prova que o arquivo foi salvo. Não abra uma nova sessão para repetir esse download: o govbr-mcp não clica de novo numa opção já pedida. Chame action start só se o usuário pedir outro extrato."
        }
        Status::Cancelled if pedido => {
            "A última chamada foi cancelada pelo cliente antes de terminar, depois de o govbr-mcp pedir o clique numa opção: o download pode ter acontecido ou não. Nada foi fechado. Peça ao usuário para conferir os downloads do navegador e a janela aberta pelo govbr-mcp. Não chame action download de novo nem use stop e start para repetir o clique."
        }
        _ => message(status),
    }
}

/// Erro de um comando ao navegador, sem nenhum dado da página.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriveError {
    /// Browse ausente, relay desconectado ou falha ao iniciar.
    Unavailable,
    /// A aba aberta pelo govbr-mcp não existe mais.
    TabLost,
    /// O comando excedeu o prazo.
    Timeout,
    /// Erro de protocolo ou resposta fora do formato esperado.
    Protocol,
}

/// Resultado de um script: apenas o valor `GOVBR:` e a flag de desvio de origem.
pub(crate) struct RunOutput {
    pub value: serde_json::Value,
    pub drift_blocked: bool,
}

/// Costura entre o motor e o navegador. Os testes usam um driver falso.
pub(crate) trait Driver: Send + 'static {
    /// Abre (ou reaproveita, com o mesmo id) a única aba no endereço de entrada, limitada às origens `allowed`.
    fn open(
        &mut self,
        entry_url: &str,
        allowed: &[String],
    ) -> impl Future<Output = Result<(), DriveError>> + Send;

    /// Roda um script fixo na nossa aba e devolve só o valor `GOVBR:` e a flag de desvio.
    fn run(
        &mut self,
        script: &Script,
    ) -> impl Future<Output = Result<RunOutput, DriveError>> + Send;

    /// Fecha a nossa aba, em melhor esforço e com prazo.
    fn close(&mut self) -> impl Future<Output = ()> + Send;
}

/// Constrói um driver novo. Em produção abre o `browse mcp`; nos testes, um falso.
pub(crate) type Launch<D> =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<D, DriveError>> + Send>> + Send + Sync>;

/// Pergunta local ao usuário antes de um download com salários. Em produção mostra o Zenity; nos testes, um falso.
pub(crate) type Confirm =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = SalaryConsent> + Send>> + Send + Sync>;

/// Passos de observação por chamada: uma observação por passo, e cada ação no máximo uma vez.
const MAX_RESUME_STEPS: usize = 4;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

struct Session<D> {
    driver: D,
    /// true depois que o open da aba concluiu. Um start ou resume cancelado antes disso tenta abrir de novo.
    opened: bool,
    authenticated_seen: bool,
    screen: Screen,
    download: DownloadState,
    last_status: Status,
}

/// Última situação conhecida, lida sem o lock da sessão (`status` nunca espera).
#[derive(Clone, Copy)]
struct Snapshot {
    status: Status,
    screen: Screen,
    download: DownloadState,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            status: Status::NotStarted,
            screen: Screen::None,
            download: DownloadState::None,
        }
    }
}

impl Snapshot {
    fn result(self, acted: bool) -> AutomationResult {
        result(self.status, self.screen, self.download, acted)
    }
}

pub(crate) struct Engine<D> {
    state: Arc<Mutex<Option<Session<D>>>>,
    snapshot: Arc<StdMutex<Snapshot>>,
    /// Escolhas já pedidas neste processo, com a situação do download. Sobrevive a stop, start e TabLost.
    downloads: Arc<StdMutex<Vec<(Choice, DownloadState)>>>,
    launch: Launch<D>,
    destinations: Arc<Destinations>,
    confirm: Confirm,
}

impl<D> Clone for Engine<D> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            snapshot: Arc::clone(&self.snapshot),
            downloads: Arc::clone(&self.downloads),
            launch: Arc::clone(&self.launch),
            destinations: Arc::clone(&self.destinations),
            confirm: Arc::clone(&self.confirm),
        }
    }
}

/// Travas de std só guardam valores copiados; um pânico anterior não as deixa inutilizáveis.
fn locked<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Passos já feitos numa chamada de resume: cada alvo vale uma vez.
#[derive(Default)]
struct CallLatch {
    shortcut: bool,
    search: bool,
    baixar: bool,
}

impl<D: Driver> Engine<D> {
    pub(crate) fn new(launch: Launch<D>, destinations: Destinations, confirm: Confirm) -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
            snapshot: Arc::new(StdMutex::new(Snapshot::default())),
            downloads: Arc::new(StdMutex::new(Vec::new())),
            launch,
            destinations: Arc::new(destinations),
            confirm,
        }
    }

    pub(crate) async fn handle(&self, p: AutomationParams) -> AutomationResult {
        if p.action == Action::Status {
            // `status` nunca espera o lock nem toca no navegador.
            let snap = *locked(&self.snapshot);
            return match validate_params(&p, snap.screen, snap.download) {
                Some(invalid) => invalid,
                None => snap.result(false),
            };
        }

        let Ok(mut guard) = self.state.try_lock() else {
            return result(Status::Busy, Screen::None, DownloadState::None, false);
        };

        let (cur_screen, cur_download) = match guard.as_ref() {
            Some(s) => (s.screen, s.download),
            None => (Screen::None, DownloadState::None),
        };

        if let Some(invalid) = validate_params(&p, cur_screen, cur_download) {
            return invalid;
        }

        let res = match p.action {
            Action::Status => unreachable!("Status handled before try_lock"),
            // Stop grava a própria situação: o download da sessão encerrada continua visível em status.
            Action::Stop => return self.handle_stop(&mut guard).await,
            Action::Start => self.handle_start(&mut guard).await,
            Action::Resume => self.handle_resume(&mut guard).await,
            Action::Download => {
                let choice = p.choice.expect("validated Some(choice) for Download");
                self.handle_download(&mut guard, choice).await
            }
        };
        self.publish(&guard);
        res
    }

    /// Registra o cancelamento para o próximo status. Não toca no navegador nem encerra a sessão.
    pub(crate) fn cancelled(&self) -> AutomationResult {
        // Com o lock ocupado, outra chamada é dona da sessão e publica a situação dela: não sobrescrevemos.
        let Ok(mut guard) = self.state.try_lock() else {
            return Snapshot {
                status: Status::Cancelled,
                ..*locked(&self.snapshot)
            }
            .result(false);
        };
        let snap = match guard.as_mut() {
            Some(session) => {
                // Grava Cancelled na sessão: uma chamada que volte cedo sem finish_session republica Cancelled.
                session.last_status = Status::Cancelled;
                Snapshot {
                    status: Status::Cancelled,
                    screen: session.screen,
                    download: session.download,
                }
            }
            // Sem sessão (por exemplo, um stop cancelado no meio do fechamento): não reporta a tela antiga.
            None => Snapshot {
                status: Status::Cancelled,
                screen: Screen::None,
                download: locked(&self.snapshot).download,
            },
        };
        *locked(&self.snapshot) = snap;
        snap.result(false)
    }

    pub(crate) async fn shutdown(&self) {
        let deadline = tokio::time::Instant::now() + SHUTDOWN_TIMEOUT;
        let Ok(mut guard) = tokio::time::timeout_at(deadline, self.state.lock()).await else {
            return;
        };
        if let Some(mut session) = guard.take() {
            let _ = tokio::time::timeout_at(deadline, session.driver.close()).await;
            drop(session);
        }
        self.publish(&guard);
    }

    /// Copia a situação da sessão para a leitura sem lock (`status`, `cancelled`).
    fn publish(&self, slot: &Option<Session<D>>) {
        let snap = match slot {
            Some(s) => Snapshot {
                status: s.last_status,
                screen: s.screen,
                download: s.download,
            },
            None => Snapshot::default(),
        };
        *locked(&self.snapshot) = snap;
    }

    fn latched(&self, choice: Choice) -> Option<DownloadState> {
        locked(&self.downloads)
            .iter()
            .find(|(c, _)| *c == choice)
            .map(|(_, state)| *state)
    }

    fn set_latch(&self, choice: Choice, state: DownloadState) {
        let mut list = locked(&self.downloads);
        match list.iter_mut().find(|(c, _)| *c == choice) {
            Some(entry) => entry.1 = state,
            None => list.push((choice, state)),
        }
    }

    /// Só usado quando a prova de que não houve clique existe (not_unique, untrusted_target ou origem errada).
    fn clear_latch(&self, choice: Choice) {
        locked(&self.downloads).retain(|(c, _)| *c != choice);
    }

    /// Fecha a aba e encerra a sessão. Grava a situação de parada, com o download da sessão encerrada.
    async fn handle_stop(&self, slot: &mut Option<Session<D>>) -> AutomationResult {
        let (download, acted) = match slot.take() {
            Some(mut session) => {
                let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, session.driver.close()).await;
                let download = session.download;
                drop(session);
                (download, true)
            }
            None => {
                // Sem sessão: repetir stop mantém o download da última parada, se houver.
                let snap = *locked(&self.snapshot);
                let download = match snap.status {
                    Status::Stopped => snap.download,
                    _ => DownloadState::None,
                };
                (download, false)
            }
        };
        *locked(&self.snapshot) = Snapshot {
            status: Status::Stopped,
            screen: Screen::None,
            download,
        };
        result(Status::Stopped, Screen::None, download, acted)
    }

    async fn handle_start(&self, slot: &mut Option<Session<D>>) -> AutomationResult {
        if slot.is_none() {
            let Ok(driver) = (self.launch)().await else {
                return result(
                    Status::BrowserUnavailable,
                    Screen::None,
                    DownloadState::None,
                    false,
                );
            };
            // O status inicial é trocado por finish_session antes de qualquer resposta.
            *slot = Some(Session {
                driver,
                opened: false,
                authenticated_seen: false,
                screen: Screen::None,
                download: DownloadState::None,
                last_status: Status::NotStarted,
            });
        }

        // Sessão já aberta: start age como resume. Sessão guardada sem open concluído (o start
        // anterior foi cancelado) abre a aba de novo, com o mesmo driver e o mesmo id.
        if slot.as_ref().is_some_and(|s| s.opened) {
            return self.run_resume(slot, false).await;
        }
        self.open_session(slot).await
    }

    async fn handle_resume(&self, slot: &mut Option<Session<D>>) -> AutomationResult {
        let Some(session) = slot.as_ref() else {
            return result(Status::NotStarted, Screen::None, DownloadState::None, false);
        };
        if !session.opened {
            return self.open_session(slot).await;
        }
        self.run_resume(slot, false).await
    }

    /// Abre a aba no endereço de entrada. Sucesso ou Timeout mantém a sessão; outras falhas encerram.
    async fn open_session(&self, slot: &mut Option<Session<D>>) -> AutomationResult {
        let allowed = self.destinations.allowed_origins();
        let open_res = slot
            .as_mut()
            .expect("session stored before open")
            .driver
            .open(&self.destinations.entry_url, &allowed)
            .await;

        match open_res {
            Ok(()) => {
                slot.as_mut().expect("session stored before open").opened = true;
                self.run_resume(slot, true).await
            }
            Err(DriveError::Unavailable) => {
                drop(slot.take());
                result(
                    Status::BrowserUnavailable,
                    Screen::None,
                    DownloadState::None,
                    false,
                )
            }
            Err(DriveError::TabLost) => {
                drop(slot.take());
                result(Status::TabLost, Screen::None, DownloadState::None, false)
            }
            Err(DriveError::Timeout) => {
                let s = slot.as_mut().expect("session stored before open");
                s.opened = true;
                finish_session(s, Status::TimedOut, false)
            }
            Err(DriveError::Protocol) => {
                let mut session = slot.take().expect("session stored before open");
                let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, session.driver.close()).await;
                drop(session);
                result(Status::Failed, Screen::None, DownloadState::None, false)
            }
        }
    }

    async fn run_resume(
        &self,
        slot: &mut Option<Session<D>>,
        initial_acted: bool,
    ) -> AutomationResult {
        {
            let session = slot.as_ref().expect("session exists during resume");
            if session.download != DownloadState::None {
                return result(
                    Status::DownloadAlreadyRequested,
                    session.screen,
                    session.download,
                    false,
                );
            }
        }
        let mut acted = initial_acted;
        let mut latch = CallLatch::default();

        for _ in 0..MAX_RESUME_STEPS {
            let obs_res = slot
                .as_mut()
                .expect("session exists during resume")
                .driver
                .run(&Script::Observe)
                .await;
            let obs = match parse_observe_output(slot, obs_res, acted) {
                Ok(obs) => obs,
                Err(res) => return res,
            };

            let next_script = {
                let session = slot.as_mut().expect("session exists");
                if let Some(res) = map_non_portal(session, obs.origin, acted) {
                    return res;
                }

                let c = obs.counts;
                match classify_portal_for_resume(session, c, &mut latch) {
                    ResumeStep::Stop(status) => return finish_session(session, status, acted),
                    ResumeStep::Run(script) => {
                        session.last_status = Status::ChoiceNotReady;
                        script
                    }
                }
            };
            self.publish(slot);

            let click_res = slot
                .as_mut()
                .expect("session exists")
                .driver
                .run(&next_script)
                .await;
            let click_out = match click_res {
                Ok(out) => out,
                // Erro de um script de ação: o clique pode ter sido enviado.
                Err(err) => return handle_driver_error(slot, err, true),
            };
            if click_out.drift_blocked {
                if matches!(
                    scripts::parse_click(&click_out.value),
                    Some(ClickOutcome::Clicked { .. })
                ) {
                    acted = true;
                }
                let session = slot.as_mut().expect("session exists");
                session.screen = Screen::Untrusted;
                return finish_session(session, Status::UntrustedOrigin, acted);
            }
            let Some(outcome) = scripts::parse_click(&click_out.value) else {
                let session = slot.as_mut().expect("session exists");
                return finish_session(session, Status::Failed, acted);
            };
            match outcome {
                ClickOutcome::Clicked { .. } => {
                    acted = true;
                }
                ClickOutcome::NotUnique(_) => {
                    let session = slot.as_mut().expect("session exists");
                    return finish_session(session, Status::AmbiguousControl, acted);
                }
                ClickOutcome::UntrustedTarget => {
                    // Nada foi clicado: o alvo levaria para fora das origens permitidas.
                    let session = slot.as_mut().expect("session exists");
                    session.screen = Screen::Untrusted;
                    return finish_session(session, Status::UntrustedOrigin, acted);
                }
                ClickOutcome::WrongOrigin => {}
            }
        }

        let session = slot.as_mut().expect("session exists");
        finish_session(session, Status::UnrecognizedScreen, acted)
    }

    async fn handle_download(
        &self,
        slot: &mut Option<Session<D>>,
        choice: Choice,
    ) -> AutomationResult {
        {
            let Some(session) = slot.as_ref() else {
                return result(Status::NotStarted, Screen::None, DownloadState::None, false);
            };
            if !session.opened {
                return result(
                    Status::ChoiceNotReady,
                    Screen::None,
                    DownloadState::None,
                    false,
                );
            }
            if session.download != DownloadState::None {
                return result(
                    Status::DownloadAlreadyRequested,
                    session.screen,
                    session.download,
                    false,
                );
            }
            // Escolha já pedida em outra sessão deste processo: nada é clicado de novo.
            // Mantemos session.download == None e session.last_status intacto para outra escolha.
            if let Some(state) = self.latched(choice) {
                return result(
                    Status::DownloadAlreadyRequested,
                    session.screen,
                    state,
                    false,
                );
            }
        }

        let obs_res = slot
            .as_mut()
            .expect("session exists")
            .driver
            .run(&Script::Observe)
            .await;
        let obs = match parse_observe_output(slot, obs_res, false) {
            Ok(obs) => obs,
            Err(res) => return res,
        };
        {
            let session = slot.as_mut().expect("session exists");
            if let Some(res) = classify_download_observation(session, obs) {
                return res;
            }
        }
        if choice == Choice::VinculosContribuicoesRemuneracoes
            && let Some(res) = self.confirm_salary(slot).await
        {
            return res;
        }
        {
            let session = slot.as_mut().expect("session exists");
            // Marca o pedido ANTES do clique, na sessão e no processo, para que um cancelamento
            // no meio do clique nunca permita um segundo clique.
            session.download = DownloadState::RequestedUnverified;
            session.last_status = Status::DownloadRequestedUnverified;
        }
        self.set_latch(choice, DownloadState::RequestedUnverified);
        self.publish(slot);

        let click_res = slot
            .as_mut()
            .expect("session exists")
            .driver
            .run(&Script::ClickChoice(choice))
            .await;
        let click_out = match click_res {
            Ok(out) => out,
            // Erro de um script de clique: o clique pode ter sido enviado.
            Err(err) => return handle_driver_error(slot, err, true),
        };
        if click_out.drift_blocked {
            let session = slot.as_mut().expect("session exists");
            session.screen = Screen::Untrusted;
            return finish_session(session, Status::UntrustedOrigin, true);
        }
        let Some(outcome) = scripts::parse_click(&click_out.value) else {
            let session = slot.as_mut().expect("session exists");
            return finish_session(session, Status::Failed, true);
        };

        match outcome {
            ClickOutcome::Clicked { download } => {
                let session = slot.as_mut().expect("session exists");
                let status = if download {
                    session.download = DownloadState::Observed;
                    Status::DownloadObserved
                } else {
                    session.download = DownloadState::RequestedUnverified;
                    Status::DownloadRequestedUnverified
                };
                self.set_latch(choice, session.download);
                finish_session(session, status, true)
            }
            ClickOutcome::NotUnique(_) => {
                // Prova de que não houve clique: a escolha pode ser pedida de novo.
                self.clear_latch(choice);
                let session = slot.as_mut().expect("session exists");
                session.download = DownloadState::None;
                finish_session(session, Status::AmbiguousControl, false)
            }
            ClickOutcome::UntrustedTarget => {
                // Nada foi clicado: a escolha pode ser pedida de novo, como em not_unique.
                self.clear_latch(choice);
                let session = slot.as_mut().expect("session exists");
                session.download = DownloadState::None;
                session.screen = Screen::Untrusted;
                finish_session(session, Status::UntrustedOrigin, false)
            }
            ClickOutcome::WrongOrigin => {
                self.clear_latch(choice);
                {
                    let session = slot.as_mut().expect("session exists");
                    session.download = DownloadState::None;
                    session.last_status = Status::ChoiceNotReady;
                }
                self.publish(slot);
                let obs_res = slot
                    .as_mut()
                    .expect("session exists")
                    .driver
                    .run(&Script::Observe)
                    .await;
                let obs = match parse_observe_output(slot, obs_res, false) {
                    Ok(obs) => obs,
                    Err(res) => return res,
                };
                let session = slot.as_mut().expect("session exists");
                classify_download_observation(session, obs)
                    .unwrap_or_else(|| finish_session(session, Status::ChoiceNotReady, false))
            }
        }
    }

    /// Pede a confirmação local e, só com o Sim, confere de novo a tela de escolha. `None` libera o clique;
    /// `Some` encerra a chamada sem clicar. Nada é guardado: cada chamada pergunta de novo.
    async fn confirm_salary(&self, slot: &mut Option<Session<D>>) -> Option<AutomationResult> {
        match (self.confirm)().await {
            SalaryConsent::Approved => {}
            SalaryConsent::Declined => {
                let session = slot.as_mut().expect("session exists");
                return Some(finish_session(
                    session,
                    Status::SalaryConsentDeclined,
                    false,
                ));
            }
            SalaryConsent::Unavailable => {
                let session = slot.as_mut().expect("session exists");
                return Some(finish_session(
                    session,
                    Status::SalaryConsentUnavailable,
                    false,
                ));
            }
        }
        // The page may have changed while the dialog was open: check it again before any click.
        let session = slot.as_mut().expect("session exists");
        let obs_res = session.driver.run(&Script::Observe).await;
        let obs = match parse_observe_output(slot, obs_res, false) {
            Ok(obs) => obs,
            Err(res) => return Some(res),
        };
        let session = slot.as_mut().expect("session exists");
        classify_download_observation(session, obs)
    }
}

enum ResumeStep {
    Stop(Status),
    Run(Script),
}

fn validate_params(
    p: &AutomationParams,
    cur_screen: Screen,
    cur_download: DownloadState,
) -> Option<AutomationResult> {
    match p.action {
        Action::Download => match p.choice {
            None => Some(result(
                Status::InvalidRequest,
                cur_screen,
                cur_download,
                false,
            )),
            Some(Choice::VinculosContribuicoesRemuneracoes) if !p.salary_confirmed => Some(result(
                Status::SalaryConfirmationRequired,
                cur_screen,
                cur_download,
                false,
            )),
            Some(c) if p.salary_confirmed && c != Choice::VinculosContribuicoesRemuneracoes => {
                Some(result(
                    Status::InvalidRequest,
                    cur_screen,
                    cur_download,
                    false,
                ))
            }
            Some(_) => None,
        },
        _ => {
            if p.choice.is_some() || p.salary_confirmed {
                Some(result(
                    Status::InvalidRequest,
                    cur_screen,
                    cur_download,
                    false,
                ))
            } else {
                None
            }
        }
    }
}

fn parse_observe_output<D>(
    slot: &mut Option<Session<D>>,
    obs_res: Result<RunOutput, DriveError>,
    acted: bool,
) -> Result<Observation, AutomationResult> {
    let out = obs_res.map_err(|err| handle_driver_error(slot, err, acted))?;
    if out.drift_blocked {
        let session = slot.as_mut().expect("session exists");
        session.screen = Screen::Untrusted;
        return Err(finish_session(session, Status::UntrustedOrigin, acted));
    }
    scripts::parse_observation(&out.value).ok_or_else(|| {
        let session = slot.as_mut().expect("session exists");
        finish_session(session, Status::Failed, acted)
    })
}

fn classify_portal_for_resume<D>(
    session: &mut Session<D>,
    c: Counts,
    latch: &mut CallLatch,
) -> ResumeStep {
    // Só o portal sem link de entrada prova que o usuário já esteve logado (clicar não prova nada).
    let portal_content = u16::from(c.shortcut)
        + u16::from(c.search)
        + u16::from(c.baixar)
        + u16::from(c.vc)
        + u16::from(c.vcr)
        + u16::from(c.ano);
    if c.entrar == 0 && portal_content > 0 {
        session.authenticated_seen = true;
    }
    if c.vc > 1 || c.vcr > 1 || c.ano > 1 {
        session.screen = Screen::Choices;
        return ResumeStep::Stop(Status::AmbiguousControl);
    }
    if c.vc == 1 && c.vcr == 1 && c.ano == 1 {
        session.screen = Screen::Choices;
        return ResumeStep::Stop(Status::ChoiceRequired);
    }
    if c.vc == 1 || c.vcr == 1 || c.ano == 1 {
        session.screen = Screen::Unknown;
        return ResumeStep::Stop(Status::UnrecognizedScreen);
    }
    if c.baixar > 1 {
        session.screen = Screen::Cnis;
        return ResumeStep::Stop(Status::AmbiguousControl);
    }
    if c.baixar == 1 {
        session.screen = Screen::Cnis;
        if latch.baixar {
            return ResumeStep::Stop(Status::UnrecognizedScreen);
        }
        latch.baixar = true;
        return ResumeStep::Run(Script::Click(Target::Baixar));
    }
    if c.shortcut > 1 {
        session.screen = Screen::Home;
        return ResumeStep::Stop(Status::AmbiguousControl);
    }
    if c.shortcut == 1 {
        session.screen = Screen::Home;
        if latch.shortcut {
            return ResumeStep::Stop(Status::UnrecognizedScreen);
        }
        latch.shortcut = true;
        return ResumeStep::Run(Script::Click(Target::Shortcut));
    }
    if c.search > 1 {
        session.screen = Screen::Home;
        return ResumeStep::Stop(Status::AmbiguousControl);
    }
    if c.search == 1 {
        session.screen = Screen::Home;
        if latch.search {
            return ResumeStep::Stop(Status::UnrecognizedScreen);
        }
        latch.search = true;
        return ResumeStep::Run(Script::SearchCnis);
    }
    if c.entrar >= 1 {
        session.screen = Screen::PortalSignIn;
        let status = if session.authenticated_seen {
            Status::SessionExpired
        } else {
            Status::SignInRequired
        };
        return ResumeStep::Stop(status);
    }
    session.screen = Screen::Unknown;
    ResumeStep::Stop(Status::UnrecognizedScreen)
}

fn classify_download_observation<D>(
    session: &mut Session<D>,
    obs: Observation,
) -> Option<AutomationResult> {
    if let Some(res) = map_non_portal(session, obs.origin, false) {
        return Some(res);
    }
    let mut latch = CallLatch::default();
    match classify_portal_for_resume(session, obs.counts, &mut latch) {
        ResumeStep::Stop(Status::ChoiceRequired) => None,
        ResumeStep::Stop(status) => Some(finish_session(session, status, false)),
        ResumeStep::Run(_) => Some(finish_session(session, Status::ChoiceNotReady, false)),
    }
}

fn map_non_portal<D>(
    session: &mut Session<D>,
    origin: Origin,
    acted: bool,
) -> Option<AutomationResult> {
    match origin {
        Origin::Other => {
            session.screen = Screen::Untrusted;
            Some(finish_session(session, Status::UntrustedOrigin, acted))
        }
        Origin::Blank => {
            session.screen = Screen::Blank;
            Some(finish_session(session, Status::UntrustedOrigin, acted))
        }
        Origin::SignIn => Some(map_sign_in(session, Screen::SignIn, acted)),
        Origin::Portal => None,
    }
}

fn map_sign_in<D>(session: &mut Session<D>, screen: Screen, acted: bool) -> AutomationResult {
    session.screen = screen;
    let status = if session.authenticated_seen {
        Status::SessionExpired
    } else {
        Status::SignInRequired
    };
    finish_session(session, status, acted)
}

fn handle_driver_error<D>(
    slot: &mut Option<Session<D>>,
    err: DriveError,
    acted: bool,
) -> AutomationResult {
    match err {
        DriveError::TabLost => {
            let (screen, download) = match slot.take() {
                Some(s) => (s.screen, s.download),
                None => (Screen::None, DownloadState::None),
            };
            result(Status::TabLost, screen, download, acted)
        }
        DriveError::Timeout => {
            let session = slot.as_mut().expect("session exists on timeout");
            finish_session(session, Status::TimedOut, acted)
        }
        DriveError::Unavailable | DriveError::Protocol => {
            let session = slot.as_mut().expect("session exists on driver error");
            finish_session(session, Status::Failed, acted)
        }
    }
}

fn finish_session<D>(session: &mut Session<D>, status: Status, acted: bool) -> AutomationResult {
    session.last_status = status;
    result(status, session.screen, session.download, acted)
}

fn result(
    status: Status,
    screen: Screen,
    download: DownloadState,
    acted: bool,
) -> AutomationResult {
    AutomationResult {
        status,
        screen,
        download,
        acted,
        message: message_for(status, download),
    }
}

/// Motor do `cnis_automation`. Clonável: os clones compartilham a mesma sessão.
#[derive(Clone)]
pub struct Automation {
    engine: Engine<BrowseDriver>,
}

impl Automation {
    /// Cria o motor sem abrir nenhum navegador.
    pub fn new() -> Self {
        let tab_id = format!("govbr-mcp-cnis-{}", std::process::id());
        let launch: Launch<BrowseDriver> = Arc::new(move || {
            let tab_id = tab_id.clone();
            Box::pin(async move { BrowseDriver::launch(tab_id).await })
        });
        let confirm: Confirm = Arc::new(|| Box::pin(async { Zenity::new().ask().await }));
        Self {
            engine: Engine::new(launch, scripts::destinations(), confirm),
        }
    }

    /// Trata uma chamada do `cnis_automation`.
    pub async fn handle(&self, p: AutomationParams) -> AutomationResult {
        self.engine.handle(p).await
    }

    /// Registra o cancelamento para o próximo status. Não toca no navegador nem encerra a sessão.
    pub fn cancelled(&self) -> AutomationResult {
        self.engine.cancelled()
    }

    /// Fecha a aba e descarta o driver, com prazo de até 3 s.
    pub async fn shutdown(&self) {
        self.engine.shutdown().await;
    }
}

impl Default for Automation {
    fn default() -> Self {
        Self::new()
    }
}
