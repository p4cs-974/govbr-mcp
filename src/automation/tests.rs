use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::scripts::{Destinations, Script, Target};
use super::{
    Action, AutomationParams, AutomationResult, Choice, Confirm, DownloadState, DriveError, Driver,
    Engine, Launch, RunOutput, Screen, Status, message, message_for,
};
use crate::consent::SalaryConsent;

/// One entry of the ordered log shared by the fake driver and the fake local confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordedScript {
    Observe,
    ClickShortcut,
    ClickBaixar,
    SearchCnis,
    ClickChoice(Choice),
    /// The local salary confirmation was asked (it never clicks).
    Confirm,
}

impl From<&Script> for RecordedScript {
    fn from(script: &Script) -> Self {
        match script {
            Script::Observe => Self::Observe,
            Script::Click(Target::Shortcut) => Self::ClickShortcut,
            Script::Click(Target::Baixar) => Self::ClickBaixar,
            Script::SearchCnis => Self::SearchCnis,
            Script::ClickChoice(choice) => Self::ClickChoice(*choice),
        }
    }
}

struct FakeRunStep {
    result: Result<RunOutput, DriveError>,
    started_tx: Option<oneshot::Sender<()>>,
    gate_rx: Option<oneshot::Receiver<()>>,
}

struct FakeConfirmStep {
    answer: SalaryConsent,
    started_tx: Option<oneshot::Sender<()>>,
    gate_rx: Option<oneshot::Receiver<()>>,
}

impl FakeConfirmStep {
    fn answer(answer: SalaryConsent) -> Self {
        Self {
            answer,
            started_tx: None,
            gate_rx: None,
        }
    }
}

impl FakeRunStep {
    fn ok(value: Value) -> Self {
        Self {
            result: Ok(RunOutput {
                value,
                drift_blocked: false,
            }),
            started_tx: None,
            gate_rx: None,
        }
    }

    fn drift(value: Value) -> Self {
        Self {
            result: Ok(RunOutput {
                value,
                drift_blocked: true,
            }),
            started_tx: None,
            gate_rx: None,
        }
    }

    fn err(err: DriveError) -> Self {
        Self {
            result: Err(err),
            started_tx: None,
            gate_rx: None,
        }
    }
}

/// Faz o próximo `open` avisar que começou e esperar até o teste liberar (ou derrubar a chamada).
struct FakeOpenBlock {
    started_tx: oneshot::Sender<()>,
    gate_rx: oneshot::Receiver<()>,
}

#[derive(Default)]
struct FakeState {
    launch_results: VecDeque<Result<(), DriveError>>,
    open_results: VecDeque<Result<(), DriveError>>,
    open_blocks: VecDeque<FakeOpenBlock>,
    launch_blocks: VecDeque<FakeOpenBlock>,
    run_steps: VecDeque<FakeRunStep>,
    confirm_steps: VecDeque<FakeConfirmStep>,
    close_gate: Option<oneshot::Receiver<()>>,
    launches: usize,
    opens: Vec<(String, Vec<String>)>,
    /// Ordered log of driver runs and confirmations (`Confirm`), shared on purpose.
    runs: Vec<RecordedScript>,
    closes: usize,
    drops: usize,
}

struct FakeDriver {
    state: Arc<StdMutex<FakeState>>,
}

impl Drop for FakeDriver {
    fn drop(&mut self) {
        self.state.lock().unwrap().drops += 1;
    }
}

impl Driver for FakeDriver {
    fn open(
        &mut self,
        entry_url: &str,
        allowed: &[String],
    ) -> impl Future<Output = Result<(), DriveError>> + Send {
        let (res, block) = {
            let mut st = self.state.lock().unwrap();
            st.opens.push((entry_url.to_string(), allowed.to_vec()));
            (
                st.open_results.pop_front().unwrap_or(Ok(())),
                st.open_blocks.pop_front(),
            )
        };
        async move {
            if let Some(block) = block {
                let _ = block.started_tx.send(());
                let _ = block.gate_rx.await;
            }
            res
        }
    }

    fn run(
        &mut self,
        script: &Script,
    ) -> impl Future<Output = Result<RunOutput, DriveError>> + Send {
        let step = {
            let mut st = self.state.lock().unwrap();
            st.runs.push(RecordedScript::from(script));
            st.run_steps
                .pop_front()
                .expect("fake driver ran out of scripted run steps")
        };
        async move {
            if let Some(tx) = step.started_tx {
                let _ = tx.send(());
            }
            if let Some(rx) = step.gate_rx {
                let _ = rx.await;
            }
            step.result
        }
    }

    fn close(&mut self) -> impl Future<Output = ()> + Send {
        let gate = {
            let mut st = self.state.lock().unwrap();
            st.closes += 1;
            st.close_gate.take()
        };
        async move {
            if let Some(rx) = gate {
                let _ = rx.await;
            }
        }
    }
}

fn test_destinations() -> Destinations {
    Destinations {
        entry_url: "https://meu.inss.gov.br/".into(),
        portal_origin: "https://meu.inss.gov.br".into(),
        sign_in_origins: vec!["https://sso.acesso.gov.br".into()],
    }
}

fn make_engine() -> (Engine<FakeDriver>, Arc<StdMutex<FakeState>>) {
    let state = Arc::new(StdMutex::new(FakeState::default()));
    let st = Arc::clone(&state);
    let launch: Launch<FakeDriver> = Arc::new(move || {
        let st = Arc::clone(&st);
        Box::pin(async move {
            let (res, block) = {
                let mut guard = st.lock().unwrap();
                guard.launches += 1;
                (
                    guard.launch_results.pop_front().unwrap_or(Ok(())),
                    guard.launch_blocks.pop_front(),
                )
            };
            if let Some(block) = block {
                let _ = block.started_tx.send(());
                let _ = block.gate_rx.await;
            }
            match res {
                Ok(()) => Ok(FakeDriver {
                    state: Arc::clone(&st),
                }),
                Err(err) => Err(err),
            }
        })
    });
    let confirm_state = Arc::clone(&state);
    let confirm: Confirm = Arc::new(move || {
        let st = Arc::clone(&confirm_state);
        Box::pin(async move {
            let step = {
                let mut guard = st.lock().unwrap();
                guard.runs.push(RecordedScript::Confirm);
                // Nothing scripted means the person did not say yes.
                guard
                    .confirm_steps
                    .pop_front()
                    .unwrap_or(FakeConfirmStep::answer(SalaryConsent::Declined))
            };
            if let Some(tx) = step.started_tx {
                let _ = tx.send(());
            }
            if let Some(rx) = step.gate_rx {
                let _ = rx.await;
            }
            step.answer
        })
    });
    (Engine::new(launch, test_destinations(), confirm), state)
}

fn params(action: Action) -> AutomationParams {
    AutomationParams {
        action,
        choice: None,
        salary_confirmed: false,
    }
}

fn download_params(choice: Choice, salary_confirmed: bool) -> AutomationParams {
    AutomationParams {
        action: Action::Download,
        choice: Some(choice),
        salary_confirmed,
    }
}

fn obs_blank() -> FakeRunStep {
    FakeRunStep::ok(json!({ "o": "blank" }))
}

fn obs_sign_in() -> FakeRunStep {
    FakeRunStep::ok(json!({ "o": "sign_in" }))
}

fn obs_other() -> FakeRunStep {
    FakeRunStep::ok(json!({ "o": "other" }))
}

#[allow(clippy::too_many_arguments)]
fn obs_portal(
    entrar: u8,
    shortcut: u8,
    search: u8,
    baixar: u8,
    vc: u8,
    vcr: u8,
    ano: u8,
) -> FakeRunStep {
    FakeRunStep::ok(json!({
        "o": "portal",
        "c": {
            "entrar": entrar,
            "shortcut": shortcut,
            "search": search,
            "baixar": baixar,
            "vc": vc,
            "vcr": vcr,
            "ano": ano,
        }
    }))
}

fn obs_choices() -> FakeRunStep {
    obs_portal(0, 0, 0, 0, 1, 1, 1)
}

fn click_ok(download: Option<bool>) -> FakeRunStep {
    match download {
        Some(d) => FakeRunStep::ok(json!({ "k": "clicked", "d": d })),
        None => FakeRunStep::ok(json!({ "k": "clicked" })),
    }
}

fn click_not_unique(n: u8) -> FakeRunStep {
    FakeRunStep::ok(json!({ "k": "not_unique", "n": n }))
}

fn click_wrong_origin() -> FakeRunStep {
    FakeRunStep::ok(json!({ "k": "origin" }))
}

fn click_untrusted_target() -> FakeRunStep {
    FakeRunStep::ok(json!({ "k": "untrusted_target" }))
}

#[test]
fn message_is_non_empty_for_every_status_and_uses_janela() {
    let every = [
        Status::NotStarted,
        Status::BrowserUnavailable,
        Status::Busy,
        Status::InvalidRequest,
        Status::SignInRequired,
        Status::SessionExpired,
        Status::ChoiceRequired,
        Status::SalaryConfirmationRequired,
        Status::SalaryConsentDeclined,
        Status::SalaryConsentUnavailable,
        Status::ChoiceNotReady,
        Status::DownloadObserved,
        Status::DownloadRequestedUnverified,
        Status::DownloadAlreadyRequested,
        Status::AmbiguousControl,
        Status::UnrecognizedScreen,
        Status::UntrustedOrigin,
        Status::TabLost,
        Status::TimedOut,
        Status::Failed,
        Status::Stopped,
        Status::Cancelled,
    ];
    for status in every {
        let msg = message(status);
        assert!(!msg.is_empty());
        assert!(
            !msg.contains("aba"),
            "status {status:?} message still mentions 'aba': {msg}"
        );
    }
}

#[tokio::test]
async fn canary_strings_never_leak_into_serialized_result() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps
            .push_back(FakeRunStep::ok(json!({ "unexpected": "CANARY_CPF_999" })));
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps
            .push_back(FakeRunStep::ok(json!({ "leak": "CANARY_SECRET_URL" })));
    }

    let r1 = engine.handle(params(Action::Start)).await;
    assert_eq!(r1.status, Status::Failed);
    let s1 = serde_json::to_string(&r1).unwrap();
    assert!(!s1.contains("CANARY_CPF_999"));

    let r2 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r2.status, Status::Failed);
    let s2 = serde_json::to_string(&r2).unwrap();
    assert!(!s2.contains("CANARY_SECRET_URL"));
}

#[tokio::test]
async fn without_session_status_resume_download_return_not_started() {
    let (engine, state) = make_engine();

    let s = engine.handle(params(Action::Status)).await;
    assert_eq!(s.status, Status::NotStarted);
    assert_eq!(s.screen, Screen::None);
    assert_eq!(s.download, DownloadState::None);
    assert!(!s.acted);

    let r = engine.handle(params(Action::Resume)).await;
    assert_eq!(r.status, Status::NotStarted);
    assert!(!r.acted);

    let d = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(d.status, Status::NotStarted);
    assert!(!d.acted);

    let st = state.lock().unwrap();
    assert_eq!(st.launches, 0);
    assert!(st.opens.is_empty());
    assert!(st.runs.is_empty());
}

#[tokio::test]
async fn happy_path_shortcut_to_download_observed() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(true)));
    }

    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(
        res,
        AutomationResult {
            status: Status::ChoiceRequired,
            screen: Screen::Choices,
            download: DownloadState::None,
            acted: true,
            message: message(Status::ChoiceRequired),
        }
    );

    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(
        dl,
        AutomationResult {
            status: Status::DownloadObserved,
            screen: Screen::Choices,
            download: DownloadState::Observed,
            acted: true,
            message: message(Status::DownloadObserved),
        }
    );

    let st = state.lock().unwrap();
    assert_eq!(st.launches, 1);
    assert_eq!(
        st.opens,
        vec![(
            "https://meu.inss.gov.br/".to_string(),
            vec![
                "https://meu.inss.gov.br".to_string(),
                "https://sso.acesso.gov.br".to_string(),
            ]
        )]
    );
    assert_eq!(
        st.runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::ClickShortcut,
            RecordedScript::Observe,
            RecordedScript::ClickBaixar,
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::ClickChoice(Choice::VinculosContribuicoes),
        ]
    );
}

#[tokio::test]
async fn happy_path_search_and_download_unverified() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(0, 0, 1, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(false)));
    }

    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(res.status, Status::ChoiceRequired);
    assert_eq!(res.screen, Screen::Choices);
    assert!(res.acted);

    let dl = engine
        .handle(download_params(Choice::ContribuicoesAnoCivil, false))
        .await;
    assert_eq!(dl.status, Status::DownloadRequestedUnverified);
    assert_eq!(dl.download, DownloadState::RequestedUnverified);
    assert!(dl.acted);

    let status_res = engine.handle(params(Action::Status)).await;
    assert_eq!(status_res.status, Status::DownloadRequestedUnverified);
    assert_eq!(status_res.download, DownloadState::RequestedUnverified);
    assert!(!status_res.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::SearchCnis,
            RecordedScript::Observe,
            RecordedScript::ClickBaixar,
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::ClickChoice(Choice::ContribuicoesAnoCivil),
        ]
    );
}

#[tokio::test]
async fn salary_choice_confirmed_downloads_and_choices_precedence_wins_over_baixar() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        // Choices visible simultaneously with baixar=1: Choices precedence wins without clicking baixar.
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 1, 1, 1));
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(true)));
        st.confirm_steps
            .push_back(FakeConfirmStep::answer(SalaryConsent::Approved));
    }

    let start = engine.handle(params(Action::Start)).await;
    assert_eq!(start.status, Status::ChoiceRequired);
    assert_eq!(start.screen, Screen::Choices);

    let dl = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(dl.status, Status::DownloadObserved);
    assert!(dl.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::Confirm,
            RecordedScript::Observe,
            RecordedScript::ClickChoice(Choice::VinculosContribuicoesRemuneracoes),
        ]
    );
}

#[tokio::test]
async fn duplicate_controls_at_each_step_return_ambiguous_without_clicking() {
    // 1. shortcut > 1
    let (engine, state) = make_engine();
    state
        .lock()
        .unwrap()
        .run_steps
        .push_back(obs_portal(0, 2, 0, 0, 0, 0, 0));
    let r = engine.handle(params(Action::Start)).await;
    assert_eq!(r.status, Status::AmbiguousControl);
    assert_eq!(r.screen, Screen::Home);
    assert_eq!(state.lock().unwrap().runs, vec![RecordedScript::Observe]);

    // 2. search > 1
    let (engine, state) = make_engine();
    state
        .lock()
        .unwrap()
        .run_steps
        .push_back(obs_portal(0, 0, 2, 0, 0, 0, 0));
    let r = engine.handle(params(Action::Start)).await;
    assert_eq!(r.status, Status::AmbiguousControl);
    assert_eq!(r.screen, Screen::Home);
    assert_eq!(state.lock().unwrap().runs, vec![RecordedScript::Observe]);

    // 3. baixar > 1
    let (engine, state) = make_engine();
    state
        .lock()
        .unwrap()
        .run_steps
        .push_back(obs_portal(0, 0, 0, 2, 0, 0, 0));
    let r = engine.handle(params(Action::Start)).await;
    assert_eq!(r.status, Status::AmbiguousControl);
    assert_eq!(r.screen, Screen::Cnis);
    assert_eq!(state.lock().unwrap().runs, vec![RecordedScript::Observe]);

    // 4. vc / vcr / ano > 1
    for counts in [
        obs_portal(0, 0, 0, 0, 2, 1, 1),
        obs_portal(0, 0, 0, 0, 1, 2, 1),
        obs_portal(0, 0, 0, 0, 1, 1, 2),
    ] {
        let (engine, state) = make_engine();
        state.lock().unwrap().run_steps.push_back(counts);
        let r = engine.handle(params(Action::Start)).await;
        assert_eq!(r.status, Status::AmbiguousControl);
        assert_eq!(r.screen, Screen::Choices);
        assert_eq!(state.lock().unwrap().runs, vec![RecordedScript::Observe]);
    }

    // 5. Click(Shortcut) returning NotUnique on Resume
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_not_unique(2));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );
    let r = engine.handle(params(Action::Resume)).await;
    assert_eq!(r.status, Status::AmbiguousControl);
    assert_eq!(r.screen, Screen::Home);
    assert!(!r.acted);
}

#[tokio::test]
async fn partial_choice_set_and_empty_portal_return_unrecognized_screen() {
    let (engine, state) = make_engine();
    state
        .lock()
        .unwrap()
        .run_steps
        .push_back(obs_portal(0, 0, 0, 0, 1, 1, 0));
    let r1 = engine.handle(params(Action::Start)).await;
    assert_eq!(r1.status, Status::UnrecognizedScreen);
    assert_eq!(r1.screen, Screen::Unknown);

    state
        .lock()
        .unwrap()
        .run_steps
        .push_back(obs_portal(0, 0, 0, 0, 0, 0, 0));
    let r2 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r2.status, Status::UnrecognizedScreen);
    assert_eq!(r2.screen, Screen::Unknown);
    assert!(!r2.acted);
}

#[tokio::test]
async fn repeated_baixar_clicks_once_then_unrecognized_screen() {
    // The portal keeps showing baixar=1 after the click: the second observation must not click again.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
    }
    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(res.status, Status::UnrecognizedScreen);
    assert_eq!(res.screen, Screen::Cnis);
    assert!(res.acted);
    assert_eq!(
        state.lock().unwrap().runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::ClickBaixar,
            RecordedScript::Observe,
        ]
    );
}

#[tokio::test]
async fn search_runs_at_most_once_per_call_even_if_search_persists() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(0, 0, 1, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 1, 0, 0, 0, 0));
    }
    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(res.status, Status::UnrecognizedScreen);
    assert_eq!(res.screen, Screen::Home);
    assert_eq!(
        state.lock().unwrap().runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::SearchCnis,
            RecordedScript::Observe,
        ]
    );
}

#[tokio::test]
async fn each_target_is_acted_once_per_call_and_steps_are_bounded() {
    // shortcut -> search -> baixar, then the portal still shows shortcut=1: no fourth click.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 1, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
    }
    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(res.status, Status::UnrecognizedScreen);
    assert_eq!(res.screen, Screen::Home);
    assert!(res.acted);
    let runs = state.lock().unwrap().runs.clone();
    assert_eq!(runs.len(), 7);
    assert_eq!(
        runs.iter()
            .filter(|r| **r == RecordedScript::ClickShortcut)
            .count(),
        1
    );
}

#[tokio::test]
async fn login_handoff_and_session_expired_mid_journey() {
    // SignIn -> Resume -> Choices -> back to SignIn => SessionExpired
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_sign_in());
    }

    let r1 = engine.handle(params(Action::Start)).await;
    assert_eq!(r1.status, Status::SignInRequired);
    assert_eq!(r1.screen, Screen::SignIn);

    let r2 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r2.status, Status::ChoiceRequired);
    assert_eq!(r2.screen, Screen::Choices);
    assert!(r2.acted);

    let r3 = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(r3.status, Status::SessionExpired);
    assert_eq!(r3.screen, Screen::SignIn);
    assert!(!r3.acted);

    // PortalSignIn (entrar >= 1) before auth -> SignInRequired; after auth -> SessionExpired
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(1, 0, 0, 0, 0, 0, 0));
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(1, 0, 0, 0, 0, 0, 0));
    }

    let p1 = engine.handle(params(Action::Start)).await;
    assert_eq!(p1.status, Status::SignInRequired);
    assert_eq!(p1.screen, Screen::PortalSignIn);

    let p2 = engine.handle(params(Action::Resume)).await;
    assert_eq!(p2.status, Status::SessionExpired);
    assert_eq!(p2.screen, Screen::PortalSignIn);
    assert!(p2.acted);
}

#[tokio::test]
async fn wrong_origin_other_blank_and_drift_blocked() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_other());
        st.run_steps.push_back(obs_blank());
        st.run_steps
            .push_back(FakeRunStep::drift(json!({ "o": "portal" })));
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps
            .push_back(FakeRunStep::drift(json!({ "k": "clicked" })));
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(FakeRunStep::drift(Value::Null));
    }

    let r1 = engine.handle(params(Action::Start)).await;
    assert_eq!(r1.status, Status::UntrustedOrigin);
    assert_eq!(r1.screen, Screen::Untrusted);

    let r2 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r2.status, Status::UntrustedOrigin);
    assert_eq!(r2.screen, Screen::Blank);

    let r3 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r3.status, Status::UntrustedOrigin);
    assert_eq!(r3.screen, Screen::Untrusted);

    let r4 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r4.status, Status::UntrustedOrigin);
    assert_eq!(r4.screen, Screen::Untrusted);
    assert!(r4.acted);

    let r5 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r5.status, Status::UntrustedOrigin);
    assert_eq!(r5.screen, Screen::Untrusted);
    assert!(!r5.acted);

    // drift_blocked during ClickChoice keeps download = RequestedUnverified
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps
            .push_back(FakeRunStep::drift(json!({ "k": "clicked", "d": true })));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::UntrustedOrigin);
    assert_eq!(dl.screen, Screen::Untrusted);
    assert_eq!(dl.download, DownloadState::RequestedUnverified);
    assert!(dl.acted);
}

#[tokio::test]
async fn repeated_start_opens_one_tab_and_repeated_resume_at_choices_does_not_click() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
    }

    let r1 = engine.handle(params(Action::Start)).await;
    assert_eq!(r1.status, Status::SignInRequired);

    // Repeated Start behaves like Resume without opening another tab
    let r2 = engine.handle(params(Action::Start)).await;
    assert_eq!(r2.status, Status::ChoiceRequired);
    assert!(!r2.acted);

    // Repeated Resume at Choices observes only and performs no clicks
    let r3 = engine.handle(params(Action::Resume)).await;
    assert_eq!(r3.status, Status::ChoiceRequired);
    assert!(!r3.acted);

    let st = state.lock().unwrap();
    assert_eq!(st.launches, 1);
    assert_eq!(st.opens.len(), 1);
    assert_eq!(
        st.runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::Observe,
        ]
    );
}

#[tokio::test]
async fn repeated_download_returns_already_requested_without_second_click() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(false)));
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let dl1 = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl1.status, Status::DownloadRequestedUnverified);
    assert_eq!(dl1.download, DownloadState::RequestedUnverified);
    assert!(dl1.acted);

    let runs_after_first = state.lock().unwrap().runs.len();

    let dl2 = engine
        .handle(download_params(Choice::ContribuicoesAnoCivil, false))
        .await;
    assert_eq!(dl2.status, Status::DownloadAlreadyRequested);
    assert_eq!(dl2.download, DownloadState::RequestedUnverified);
    assert!(!dl2.acted);
    assert_eq!(state.lock().unwrap().runs.len(), runs_after_first);
}

#[tokio::test]
async fn validation_rejects_salary_unconfirmed_and_invalid_combos_without_browser_call() {
    let (engine, state) = make_engine();
    state.lock().unwrap().run_steps.push_back(obs_choices());

    let start = engine.handle(params(Action::Start)).await;
    assert_eq!(start.status, Status::ChoiceRequired);

    // Salary choice without salary_confirmed=true -> SalaryConfirmationRequired
    let sal = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            false,
        ))
        .await;
    assert_eq!(sal.status, Status::SalaryConfirmationRequired);
    assert_eq!(sal.screen, Screen::Choices);
    assert!(!sal.acted);

    // Invalid combos
    let invalid_cases = [
        AutomationParams {
            action: Action::Start,
            choice: Some(Choice::VinculosContribuicoes),
            salary_confirmed: false,
        },
        AutomationParams {
            action: Action::Resume,
            choice: Some(Choice::ContribuicoesAnoCivil),
            salary_confirmed: false,
        },
        AutomationParams {
            action: Action::Status,
            choice: Some(Choice::VinculosContribuicoes),
            salary_confirmed: false,
        },
        AutomationParams {
            action: Action::Stop,
            choice: None,
            salary_confirmed: true,
        },
        AutomationParams {
            action: Action::Download,
            choice: None,
            salary_confirmed: false,
        },
        download_params(Choice::VinculosContribuicoes, true),
        download_params(Choice::ContribuicoesAnoCivil, true),
    ];

    for bad in invalid_cases {
        let res = engine.handle(bad).await;
        assert_eq!(res.status, Status::InvalidRequest);
        assert_eq!(res.screen, Screen::Choices);
        assert!(!res.acted);
    }

    // last_status was NOT overwritten by validation errors
    let st_res = engine.handle(params(Action::Status)).await;
    assert_eq!(st_res.status, Status::ChoiceRequired);
    assert_eq!(state.lock().unwrap().runs, vec![RecordedScript::Observe]);
}

#[tokio::test]
async fn download_on_non_choice_screen_returns_choice_not_ready_without_click() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );

    let r_home = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(r_home.status, Status::ChoiceNotReady);
    assert_eq!(r_home.screen, Screen::Home);
    assert!(!r_home.acted);

    let r_cnis = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(r_cnis.status, Status::ChoiceNotReady);
    assert_eq!(r_cnis.screen, Screen::Cnis);
    assert!(!r_cnis.acted);

    assert_eq!(
        state.lock().unwrap().runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::Observe,
        ]
    );
}

#[tokio::test]
async fn click_choice_not_unique_and_wrong_origin_restore_download_none() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_not_unique(2));
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_wrong_origin());
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(true)));
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let r1 = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(r1.status, Status::AmbiguousControl);
    assert_eq!(r1.download, DownloadState::None);
    assert!(!r1.acted);

    let r2 = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(r2.status, Status::SessionExpired);
    assert_eq!(r2.screen, Screen::SignIn);
    assert_eq!(r2.download, DownloadState::None);
    assert!(!r2.acted);

    let r3 = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(r3.status, Status::DownloadObserved);
    assert_eq!(r3.download, DownloadState::Observed);
    assert!(r3.acted);
}

#[tokio::test]
async fn tab_lost_clears_session_and_timeout_keeps_session() {
    // Launch failure -> BrowserUnavailable, no session stored
    let (engine, state) = make_engine();
    state
        .lock()
        .unwrap()
        .launch_results
        .push_back(Err(DriveError::Unavailable));
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::BrowserUnavailable
    );
    assert_eq!(
        engine.handle(params(Action::Status)).await.status,
        Status::NotStarted
    );

    // Open Timeout -> keeps session; Resume succeeds; Observe Timeout -> keeps session; TabLost -> clears session
    {
        let mut st = state.lock().unwrap();
        st.open_results.push_back(Err(DriveError::Timeout));
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::Timeout));
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::TabLost));
        // Second session after TabLost:
        st.run_steps.push_back(obs_choices());
    }

    let r_open_to = engine.handle(params(Action::Start)).await;
    assert_eq!(r_open_to.status, Status::TimedOut);
    assert!(!r_open_to.acted);
    assert_eq!(
        engine.handle(params(Action::Status)).await.status,
        Status::TimedOut
    );

    let r_run_to = engine.handle(params(Action::Resume)).await;
    assert_eq!(r_run_to.status, Status::TimedOut);
    assert_eq!(r_run_to.screen, Screen::Home);
    assert!(r_run_to.acted);

    let r_lost = engine.handle(params(Action::Resume)).await;
    assert_eq!(r_lost.status, Status::TabLost);
    assert_eq!(r_lost.screen, Screen::Home);
    assert!(!r_lost.acted);

    assert_eq!(
        engine.handle(params(Action::Status)).await.status,
        Status::NotStarted
    );

    // New Start opens a fresh session
    let r_new = engine.handle(params(Action::Start)).await;
    assert_eq!(r_new.status, Status::ChoiceRequired);
    assert_eq!(state.lock().unwrap().launches, 3);
    assert_eq!(state.lock().unwrap().opens.len(), 2);
}

#[tokio::test]
async fn cancel_mid_download_prevents_second_click() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(FakeRunStep {
            result: Ok(RunOutput {
                value: json!({ "k": "clicked", "d": true }),
                drift_blocked: false,
            }),
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    {
        let dl_fut = engine.handle(download_params(Choice::VinculosContribuicoes, false));
        tokio::pin!(dl_fut);
        tokio::select! {
            _ = &mut dl_fut => panic!("download future finished before gate"),
            _ = started_rx => {}
        }
        // Dropping dl_fut here simulates request cancellation mid-click.
    }

    let status_res = engine.handle(params(Action::Status)).await;
    assert_eq!(status_res.status, Status::DownloadRequestedUnverified);
    assert_eq!(status_res.download, DownloadState::RequestedUnverified);

    let retry = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(retry.status, Status::DownloadAlreadyRequested);
    assert_eq!(retry.download, DownloadState::RequestedUnverified);
    assert!(!retry.acted);

    let click_choice_count = state
        .lock()
        .unwrap()
        .runs
        .iter()
        .filter(|r| matches!(r, RecordedScript::ClickChoice(_)))
        .count();
    assert_eq!(click_choice_count, 1);
}

#[tokio::test]
async fn busy_returned_when_another_call_is_in_flight() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(FakeRunStep {
            result: Ok(RunOutput {
                value: json!({ "o": "sign_in" }),
                drift_blocked: false,
            }),
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }

    let engine_bg = engine.clone();
    let bg_fut = tokio::spawn(async move { engine_bg.handle(params(Action::Start)).await });

    started_rx.await.unwrap();

    let snap_status = engine.handle(params(Action::Status)).await;
    assert_eq!(snap_status.status, Status::NotStarted);
    assert_eq!(snap_status.screen, Screen::None);
    assert_eq!(snap_status.download, DownloadState::None);
    assert!(!snap_status.acted);

    let busy_resume = engine.handle(params(Action::Resume)).await;
    assert_eq!(busy_resume.status, Status::Busy);
    assert!(!busy_resume.acted);

    let busy_stop = engine.handle(params(Action::Stop)).await;
    assert_eq!(busy_stop.status, Status::Busy);
    assert!(!busy_stop.acted);

    let _ = gate_tx.send(());
    let bg_res = bg_fut.await.unwrap();
    assert_eq!(bg_res.status, Status::SignInRequired);
}

#[tokio::test]
async fn stop_is_idempotent_and_closes_driver() {
    let (engine, state) = make_engine();

    let stop0 = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop0.status, Status::Stopped);
    assert!(!stop0.acted);
    assert_eq!(state.lock().unwrap().closes, 0);

    state.lock().unwrap().run_steps.push_back(obs_sign_in());
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );

    let stop1 = engine.handle(params(Action::Stop)).await;
    assert_eq!(
        stop1,
        AutomationResult {
            status: Status::Stopped,
            screen: Screen::None,
            download: DownloadState::None,
            acted: true,
            message: message(Status::Stopped),
        }
    );

    let stop2 = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop2.status, Status::Stopped);
    assert!(!stop2.acted);

    let st = state.lock().unwrap();
    assert_eq!(st.closes, 1);
    assert_eq!(st.drops, 1);
}

#[tokio::test]
async fn shutdown_closes_active_driver_within_bound_and_clears_session() {
    let (engine, state) = make_engine();
    state.lock().unwrap().run_steps.push_back(obs_sign_in());
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );

    engine.shutdown().await;
    assert_eq!(
        engine.handle(params(Action::Status)).await.status,
        Status::NotStarted
    );
    {
        let st = state.lock().unwrap();
        assert_eq!(st.closes, 1);
        assert_eq!(st.drops, 1);
    }

    // Hung close() is bounded by the 3 s shutdown timeout.
    let (engine2, state2) = make_engine();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state2.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.close_gate = Some(gate_rx);
    }
    assert_eq!(
        engine2.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );

    let started = Instant::now();
    engine2.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(
        engine2.handle(params(Action::Status)).await.status,
        Status::NotStarted
    );
    assert_eq!(state2.lock().unwrap().drops, 1);
}

#[tokio::test]
async fn open_protocol_error_clears_session_so_retry_start_succeeds() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.open_results.push_back(Err(DriveError::Protocol));
        st.open_results.push_back(Ok(()));
        st.run_steps.push_back(obs_sign_in());
    }

    let first = engine.handle(params(Action::Start)).await;
    assert_eq!(first.status, Status::Failed);
    assert_eq!(first.screen, Screen::None);
    assert_eq!(first.download, DownloadState::None);
    assert!(!first.acted);

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::NotStarted);

    let retry = engine.handle(params(Action::Start)).await;
    assert_eq!(retry.status, Status::SignInRequired);
    assert_eq!(retry.screen, Screen::SignIn);
    assert!(retry.acted);

    let st = state.lock().unwrap();
    assert_eq!(st.launches, 2);
    assert_eq!(st.opens.len(), 2);
    assert_eq!(st.closes, 1);
    assert_eq!(st.drops, 1);
}

#[tokio::test]
async fn start_and_resume_after_download_return_already_requested() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(true)));
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::DownloadObserved);
    assert_eq!(dl.download, DownloadState::Observed);

    let runs_after_dl = state.lock().unwrap().runs.len();

    let res_resume = engine.handle(params(Action::Resume)).await;
    assert_eq!(res_resume.status, Status::DownloadAlreadyRequested);
    assert_eq!(res_resume.screen, Screen::Choices);
    assert_eq!(res_resume.download, DownloadState::Observed);
    assert!(!res_resume.acted);

    let res_start = engine.handle(params(Action::Start)).await;
    assert_eq!(res_start.status, Status::DownloadAlreadyRequested);
    assert_eq!(res_start.screen, Screen::Choices);
    assert_eq!(res_start.download, DownloadState::Observed);
    assert!(!res_start.acted);

    // No extra driver runs and last_status stays DownloadObserved.
    assert_eq!(state.lock().unwrap().runs.len(), runs_after_dl);
    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::DownloadObserved);
    assert_eq!(status.download, DownloadState::Observed);
}

#[tokio::test]
async fn wrong_origin_with_mid_observe_cancel_or_failure_does_not_retain_download_requested() {
    // 1. Mid-observe cancellation after WrongOrigin clears DownloadRequestedUnverified and sets ChoiceNotReady.
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_wrong_origin());
        st.run_steps.push_back(FakeRunStep {
            result: Ok(RunOutput {
                value: json!({ "o": "sign_in" }),
                drift_blocked: false,
            }),
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    {
        let dl_fut = engine.handle(download_params(Choice::VinculosContribuicoes, false));
        tokio::pin!(dl_fut);
        tokio::select! {
            _ = &mut dl_fut => panic!("download future finished before follow-up observe gate"),
            _ = started_rx => {}
        }
    }

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::ChoiceNotReady);
    assert_eq!(status.download, DownloadState::None);

    // 2. Mid-observe failure after WrongOrigin also does not retain DownloadRequestedUnverified.
    let (engine2, state2) = make_engine();
    {
        let mut st = state2.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_wrong_origin());
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::Timeout));
    }
    assert_eq!(
        engine2.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl_err = engine2
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl_err.status, Status::TimedOut);
    assert_eq!(dl_err.download, DownloadState::None);
    assert_eq!(
        engine2.handle(params(Action::Status)).await.status,
        Status::TimedOut
    );
}

#[tokio::test]
async fn cancel_mid_click_in_resume_does_not_leave_sign_in_required_with_cnis_screen() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
        st.run_steps.push_back(FakeRunStep {
            result: Ok(RunOutput {
                value: json!({ "k": "clicked" }),
                drift_blocked: false,
            }),
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );
    {
        let resume_fut = engine.handle(params(Action::Resume));
        tokio::pin!(resume_fut);
        tokio::select! {
            _ = &mut resume_fut => panic!("resume future finished before click gate"),
            _ = started_rx => {}
        }
    }

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.screen, Screen::Cnis);
    assert_eq!(status.status, Status::ChoiceNotReady);
}

fn approve_next() -> FakeConfirmStep {
    FakeConfirmStep::answer(SalaryConsent::Approved)
}

fn answer_next(answer: SalaryConsent) -> FakeConfirmStep {
    FakeConfirmStep::answer(answer)
}

fn click_choice_count(runs: &[RecordedScript], choice: Choice) -> usize {
    runs.iter()
        .filter(|r| **r == RecordedScript::ClickChoice(choice))
        .count()
}

#[tokio::test]
async fn salary_download_approved_confirms_strictly_before_one_click() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download: first observe
        st.run_steps.push_back(obs_choices()); // download: re-observe after Sim
        st.run_steps.push_back(click_ok(Some(true)));
        st.confirm_steps.push_back(approve_next());
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let dl = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(dl.status, Status::DownloadObserved);
    assert_eq!(dl.download, DownloadState::Observed);
    assert!(dl.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::Confirm,
            RecordedScript::Observe,
            RecordedScript::ClickChoice(Choice::VinculosContribuicoesRemuneracoes),
        ]
    );
}

#[tokio::test]
async fn salary_download_declined_never_clicks_and_later_plain_download_still_clicks() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // salary download: observe
        st.run_steps.push_back(obs_choices()); // plain download: observe
        st.run_steps.push_back(click_ok(Some(true)));
        st.confirm_steps
            .push_back(answer_next(SalaryConsent::Declined));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let salary = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(salary.status, Status::SalaryConsentDeclined);
    assert_eq!(salary.download, DownloadState::None);
    assert!(!salary.acted);
    assert_eq!(salary.screen, Screen::Choices);

    // No latch: the declined consent does not block a later download of another option.
    let plain = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(plain.status, Status::DownloadObserved);
    assert!(plain.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
        0
    );
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoes),
        1
    );
}

#[tokio::test]
async fn salary_download_unavailable_never_clicks() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.confirm_steps
            .push_back(answer_next(SalaryConsent::Unavailable));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let dl = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(dl.status, Status::SalaryConsentUnavailable);
    assert_eq!(dl.download, DownloadState::None);
    assert!(!dl.acted);
    assert_eq!(
        click_choice_count(
            &state.lock().unwrap().runs,
            Choice::VinculosContribuicoesRemuneracoes
        ),
        0
    );
}

#[tokio::test]
async fn salary_choice_without_flag_is_refused_before_any_driver_or_consent_call() {
    let (engine, state) = make_engine();

    let res = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            false,
        ))
        .await;
    assert_eq!(res.status, Status::SalaryConfirmationRequired);
    assert!(!res.acted);

    let st = state.lock().unwrap();
    assert_eq!(st.launches, 0);
    assert!(
        st.runs.is_empty(),
        "no driver or consent call: {:?}",
        st.runs
    );
}

#[tokio::test]
async fn plain_and_civil_year_downloads_never_open_the_confirmation() {
    for choice in [Choice::VinculosContribuicoes, Choice::ContribuicoesAnoCivil] {
        let (engine, state) = make_engine();
        {
            let mut st = state.lock().unwrap();
            st.run_steps.push_back(obs_choices());
            st.run_steps.push_back(obs_choices());
            st.run_steps.push_back(click_ok(Some(true)));
        }
        assert_eq!(
            engine.handle(params(Action::Start)).await.status,
            Status::ChoiceRequired
        );
        let dl = engine.handle(download_params(choice, false)).await;
        assert_eq!(dl.status, Status::DownloadObserved, "{choice:?}");

        let st = state.lock().unwrap();
        assert!(
            !st.runs.contains(&RecordedScript::Confirm),
            "{choice:?} must not ask: {:?}",
            st.runs
        );
    }
}

#[tokio::test]
async fn approved_but_page_changed_during_consent_clicks_nothing() {
    let changed: [(&str, FakeRunStep, Status); 4] = [
        ("sign in", obs_sign_in(), Status::SessionExpired),
        ("other origin", obs_other(), Status::UntrustedOrigin),
        (
            "duplicate choices",
            obs_portal(0, 0, 0, 0, 2, 1, 1),
            Status::AmbiguousControl,
        ),
        (
            "partial choices",
            obs_portal(0, 0, 0, 0, 1, 1, 0),
            Status::UnrecognizedScreen,
        ),
    ];
    for (label, step, expected) in changed {
        let (engine, state) = make_engine();
        {
            let mut st = state.lock().unwrap();
            st.run_steps.push_back(obs_choices()); // start
            st.run_steps.push_back(obs_choices()); // download: first observe
            st.run_steps.push_back(step); // re-observe after Sim
            st.confirm_steps.push_back(approve_next());
        }
        assert_eq!(
            engine.handle(params(Action::Start)).await.status,
            Status::ChoiceRequired,
            "{label}"
        );
        let dl = engine
            .handle(download_params(
                Choice::VinculosContribuicoesRemuneracoes,
                true,
            ))
            .await;
        assert_eq!(dl.status, expected, "{label}");
        assert_eq!(dl.download, DownloadState::None, "{label}");
        assert!(!dl.acted, "{label}");

        let st = state.lock().unwrap();
        assert_eq!(
            st.runs.last(),
            Some(&RecordedScript::Observe),
            "{label}: the re-check is the last driver call"
        );
        assert_eq!(
            click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
            0,
            "{label}"
        );
    }
}

#[tokio::test]
async fn salary_download_off_the_choices_screen_never_asks() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );

    let dl = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(dl.status, Status::ChoiceNotReady);
    assert!(!dl.acted);

    let st = state.lock().unwrap();
    assert!(!st.runs.contains(&RecordedScript::Confirm), "{:?}", st.runs);
    assert!(st.runs.iter().all(|r| *r == RecordedScript::Observe));
}

#[tokio::test]
async fn request_dropped_during_consent_clicks_nothing_and_next_call_works() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // first download: observe
        st.run_steps.push_back(obs_choices()); // next download: observe
        st.run_steps.push_back(obs_choices()); // next download: re-observe
        st.run_steps.push_back(click_ok(Some(true)));
        st.confirm_steps.push_back(FakeConfirmStep {
            answer: SalaryConsent::Approved,
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
        st.confirm_steps.push_back(approve_next());
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    {
        let dl_fut = engine.handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ));
        tokio::pin!(dl_fut);
        tokio::select! {
            _ = &mut dl_fut => panic!("download finished while the consent was pending"),
            _ = started_rx => {}
        }
        // Dropping dl_fut here cancels the request while the dialog is open.
    }

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.download, DownloadState::None);
    assert_eq!(status.status, Status::ChoiceRequired);
    assert_eq!(
        click_choice_count(
            &state.lock().unwrap().runs,
            Choice::VinculosContribuicoesRemuneracoes
        ),
        0
    );

    let next = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(next.status, Status::DownloadObserved);
    assert_eq!(
        click_choice_count(
            &state.lock().unwrap().runs,
            Choice::VinculosContribuicoesRemuneracoes
        ),
        1
    );
}

#[tokio::test]
async fn busy_while_the_consent_dialog_is_open() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // salary download: observe
        st.confirm_steps.push_back(FakeConfirmStep {
            answer: SalaryConsent::Declined,
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let engine_bg = engine.clone();
    let bg = tokio::spawn(async move {
        engine_bg
            .handle(download_params(
                Choice::VinculosContribuicoesRemuneracoes,
                true,
            ))
            .await
    });
    started_rx.await.unwrap();

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::ChoiceRequired);
    assert_eq!(status.screen, Screen::Choices);
    assert_eq!(status.download, DownloadState::None);
    assert!(!status.acted);

    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Busy
    );
    assert_eq!(
        engine.handle(params(Action::Resume)).await.status,
        Status::Busy
    );
    assert_eq!(
        engine
            .handle(download_params(Choice::VinculosContribuicoes, false))
            .await
            .status,
        Status::Busy
    );

    let _ = gate_tx.send(());
    let res = bg.await.unwrap();
    assert_eq!(res.status, Status::SalaryConsentDeclined);
    assert!(!res.acted);

    let after = engine.handle(params(Action::Status)).await;
    assert_eq!(after.status, Status::SalaryConsentDeclined);
    assert_eq!(after.screen, Screen::Choices);
    assert_eq!(after.download, DownloadState::None);
}

#[tokio::test]
async fn two_salary_requests_each_ask_and_only_the_second_approval_clicks() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // first request: observe
        st.run_steps.push_back(obs_choices()); // second request: observe
        st.run_steps.push_back(obs_choices()); // second request: re-observe
        st.run_steps.push_back(click_ok(Some(true)));
        st.confirm_steps
            .push_back(answer_next(SalaryConsent::Declined));
        st.confirm_steps.push_back(approve_next());
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let first = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(first.status, Status::SalaryConsentDeclined);

    let second = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(second.status, Status::DownloadObserved);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs
            .iter()
            .filter(|r| **r == RecordedScript::Confirm)
            .count(),
        2
    );
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
        1
    );
}

#[tokio::test]
async fn salary_flag_alone_cannot_bypass_local_consent() {
    for answer in [SalaryConsent::Declined, SalaryConsent::Unavailable] {
        let (engine, state) = make_engine();
        {
            let mut st = state.lock().unwrap();
            st.run_steps.push_back(obs_choices());
            st.run_steps.push_back(obs_choices());
            st.confirm_steps.push_back(answer_next(answer));
        }
        assert_eq!(
            engine.handle(params(Action::Start)).await.status,
            Status::ChoiceRequired
        );
        let res = engine
            .handle(download_params(
                Choice::VinculosContribuicoesRemuneracoes,
                true,
            ))
            .await;
        assert!(!res.acted, "{answer:?}");
        assert_eq!(res.download, DownloadState::None, "{answer:?}");

        let st = state.lock().unwrap();
        assert_eq!(
            click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
            0,
            "{answer:?}"
        );
    }
}

#[test]
fn choice_required_and_cnis_select_name_the_three_options_and_their_meanings() {
    let labels = [
        "“Vínculos e contribuições”",
        "“Vínculos, contribuições e remunerações”",
        "“Contribuições por Ano Civil (a partir de 11/2019)”",
    ];
    let tails = [
        "serve para comprovar vínculos sem valores de salário",
        "inclui os valores de salário (remunerações)",
        "mostra a visão anual das contribuições a partir de 11/2019",
    ];
    let select = crate::cnis::guide(crate::cnis::CnisStep::Select).instruction;
    for (name, text) in [
        ("ChoiceRequired", message(Status::ChoiceRequired)),
        ("cnis Select", select),
    ] {
        for label in labels {
            assert!(text.contains(label), "{name} misses {label}");
        }
        for tail in tails {
            assert!(text.contains(tail), "{name} misses {tail}");
        }
    }
}

#[test]
fn unverified_requested_and_stopped_messages_never_tell_the_agent_to_retry() {
    for status in [
        Status::DownloadRequestedUnverified,
        Status::DownloadAlreadyRequested,
    ] {
        let msg = message(status);
        assert!(msg.contains("stop e start"), "{status:?}: {msg}");
    }
    assert!(
        message_for(Status::Stopped, DownloadState::Observed).contains("Não abra uma nova sessão")
    );

    let every = [
        Status::DownloadRequestedUnverified,
        Status::DownloadAlreadyRequested,
        Status::Stopped,
        Status::SalaryConsentDeclined,
        Status::SalaryConsentUnavailable,
    ];
    for status in every {
        let msg = message(status);
        assert!(!msg.contains("tente de novo"), "{status:?}: {msg}");
        assert!(!msg.contains("tentar novamente"), "{status:?}: {msg}");
    }
}

#[tokio::test]
async fn landing_with_shortcut_and_sign_in_link_is_sign_in_required_on_first_login() {
    // Public landing: shortcut=1 and "Entrar com gov.br" both visible. Clicking the shortcut proves
    // nothing about login, so the first sign-in page must answer sign_in_required, not session_expired.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(1, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_sign_in());
    }

    let first = engine.handle(params(Action::Start)).await;
    assert_eq!(first.status, Status::SignInRequired);
    assert_eq!(first.screen, Screen::SignIn);
    assert!(first.acted);

    // Still on the sign-in page: still a first login, not an expiry.
    let again = engine.handle(params(Action::Resume)).await;
    assert_eq!(again.status, Status::SignInRequired);
    assert!(!again.acted);

    // After real portal content (entrar == 0), a sign-in page means the session expired.
    let logged = engine.handle(params(Action::Resume)).await;
    assert_eq!(logged.status, Status::ChoiceRequired);
    let expired = engine.handle(params(Action::Resume)).await;
    assert_eq!(expired.status, Status::SessionExpired);
    assert_eq!(expired.screen, Screen::SignIn);
}

#[tokio::test]
async fn click_timeout_reports_acted_and_observe_timeout_before_any_click_does_not() {
    // A timed-out click may have been dispatched: acted=true.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::Timeout));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );
    let click_to = engine.handle(params(Action::Resume)).await;
    assert_eq!(click_to.status, Status::TimedOut);
    assert_eq!(click_to.screen, Screen::Home);
    assert!(click_to.acted);
    assert_eq!(
        state.lock().unwrap().runs.last(),
        Some(&RecordedScript::ClickShortcut)
    );

    // Start whose first observation times out reports acted=true because open() already ran;
    // a subsequent Resume whose first observation times out has clicked nothing (acted=false).
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::Timeout));
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::Timeout));
        st.run_steps.push_back(obs_sign_in());
    }
    let obs_to = engine.handle(params(Action::Start)).await;
    assert_eq!(obs_to.status, Status::TimedOut);
    assert!(obs_to.acted, "start already opened the tab");

    let resume_obs_to = engine.handle(params(Action::Resume)).await;
    assert_eq!(resume_obs_to.status, Status::TimedOut);
    assert!(!resume_obs_to.acted);

    let resumed = engine.handle(params(Action::Resume)).await;
    assert_eq!(resumed.status, Status::SignInRequired);
    assert!(!resumed.acted);
}

#[tokio::test]
async fn download_click_timeout_reports_acted_true_and_keeps_the_latch() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::Timeout));
        st.run_steps.push_back(obs_choices());
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::TimedOut);
    assert!(dl.acted);
    assert_eq!(dl.download, DownloadState::RequestedUnverified);

    // Even after Stop -> Start, the process latch blocks a repeat click.
    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Stopped
    );
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let repeat = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(repeat.status, Status::DownloadAlreadyRequested);
    assert_eq!(repeat.download, DownloadState::RequestedUnverified);
    assert!(!repeat.acted);
    assert_eq!(
        click_choice_count(&state.lock().unwrap().runs, Choice::VinculosContribuicoes),
        1
    );
}

#[tokio::test]
async fn cancelled_result_is_cancelled_and_leaves_session_alone_but_shows_on_status() {
    let (engine, state) = make_engine();
    state.lock().unwrap().run_steps.push_back(obs_choices());
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let cancelled = engine.cancelled();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(cancelled.screen, Screen::Choices);
    assert_eq!(cancelled.download, DownloadState::None);
    assert!(!cancelled.acted);
    assert_eq!(cancelled.message, message(Status::Cancelled));

    // The next status shows the cancel; nothing was closed.
    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::Cancelled);
    assert_eq!(status.screen, Screen::Choices);
    assert_eq!(status.message, message(Status::Cancelled));
    let st = state.lock().unwrap();
    assert_eq!(st.closes, 0);
    assert_eq!(st.drops, 0);
}

/// U1: stop reports the closed session's download; repeats keep it; a new session starts clean
/// but the same choice is not clicked again in this process.
#[tokio::test]
async fn stop_after_observed_download_reports_it_and_start_cannot_click_it_again() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download: observe
        st.run_steps.push_back(click_ok(Some(true)));
        st.run_steps.push_back(obs_choices()); // start after stop
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::DownloadObserved);

    let stop = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop.status, Status::Stopped);
    assert_eq!(stop.screen, Screen::None);
    assert_eq!(stop.download, DownloadState::Observed);
    assert!(stop.acted);
    assert_eq!(
        stop.message,
        message_for(Status::Stopped, DownloadState::Observed)
    );
    assert!(stop.message.contains("Não abra uma nova sessão"));

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::Stopped);
    assert_eq!(status.screen, Screen::None);
    assert_eq!(status.download, DownloadState::Observed);

    let repeat = engine.handle(params(Action::Stop)).await;
    assert_eq!(repeat.status, Status::Stopped);
    assert_eq!(repeat.download, DownloadState::Observed);
    assert!(!repeat.acted);

    let started = engine.handle(params(Action::Start)).await;
    assert_eq!(started.status, Status::ChoiceRequired);
    assert_eq!(started.download, DownloadState::None);

    let again = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(again.status, Status::DownloadAlreadyRequested);
    assert_eq!(again.download, DownloadState::Observed);
    assert!(!again.acted);
    assert!(again.message.contains("sessão anterior"));

    let st = state.lock().unwrap();
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoes),
        1
    );
    assert_eq!(st.closes, 1);
}

/// U2: stop after a click whose download was not seen reports requested_unverified.
#[tokio::test]
async fn stop_after_requested_unverified_download_reports_requested_unverified() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(false)));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::DownloadRequestedUnverified);

    let stop = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop.status, Status::Stopped);
    assert_eq!(stop.download, DownloadState::RequestedUnverified);
    assert_eq!(
        stop.message,
        message_for(Status::Stopped, DownloadState::RequestedUnverified)
    );
}

/// U3: stop with no download pedido keeps download none and the plain stopped message.
#[tokio::test]
async fn stop_without_any_download_keeps_download_none_and_plain_stopped_message() {
    // start -> stop
    let (engine, state) = make_engine();
    state.lock().unwrap().run_steps.push_back(obs_sign_in());
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );
    let stop = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop.download, DownloadState::None);
    assert_eq!(stop.message, message(Status::Stopped));
    assert!(stop.message.contains("Nenhum download foi pedido"));
    assert!(!stop.message.contains("repetir"));

    // salary declined -> stop: nothing was clicked, so nothing was requested.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download: observe
        st.confirm_steps
            .push_back(answer_next(SalaryConsent::Declined));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let declined = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(declined.status, Status::SalaryConsentDeclined);
    assert_eq!(declined.download, DownloadState::None);

    let stop = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop.download, DownloadState::None);
    assert_eq!(stop.message, message(Status::Stopped));
    assert!(stop.message.contains("Nenhum download foi pedido"));
    assert!(!stop.message.contains("repetir"));
}

/// U4: a cancel while the local confirmation is open is visible on the next status, closes nothing,
/// and the next resume continues from the current screen.
#[tokio::test]
async fn cancel_is_visible_on_next_status_and_next_resume_continues() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // salary download: observe
        st.run_steps.push_back(obs_choices()); // resume after the cancel
        st.confirm_steps.push_back(FakeConfirmStep {
            answer: SalaryConsent::Approved,
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    {
        let dl_fut = engine.handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ));
        tokio::pin!(dl_fut);
        tokio::select! {
            _ = &mut dl_fut => panic!("download finished before the confirmation gate"),
            _ = started_rx => {}
        }
        // Dropping dl_fut here simulates the client cancelling while the confirmation is open.
    }

    let cancelled = engine.cancelled();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(cancelled.screen, Screen::Choices);
    assert_eq!(cancelled.download, DownloadState::None);
    assert!(!cancelled.acted);
    assert_eq!(cancelled.message, message(Status::Cancelled));

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::Cancelled);
    assert_eq!(status.screen, Screen::Choices);
    assert_eq!(status.download, DownloadState::None);
    assert_eq!(status.message, message(Status::Cancelled));

    {
        let st = state.lock().unwrap();
        assert_eq!(st.closes, 0);
        assert_eq!(
            click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
            0
        );
    }

    let resumed = engine.handle(params(Action::Resume)).await;
    assert_eq!(resumed.status, Status::ChoiceRequired);
    assert_eq!(
        engine.handle(params(Action::Status)).await.status,
        Status::ChoiceRequired
    );
}

/// A1: a cancel that lands while stop is still closing the tab (the session is already taken, the
/// snapshot is still the pre-stop one) reports screen none, not the screen of the closed session.
#[tokio::test]
async fn cancel_during_stop_close_reports_no_screen() {
    let (engine, state) = make_engine();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.close_gate = Some(gate_rx);
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    // The gated close holds stop open; the timeout drops it the way a client cancel would.
    let stop = tokio::time::timeout(
        Duration::from_millis(50),
        engine.handle(params(Action::Stop)),
    )
    .await;
    assert!(
        stop.is_err(),
        "stop must still be waiting on the gated close"
    );
    assert_eq!(state.lock().unwrap().closes, 1);

    let cancelled = engine.cancelled();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(cancelled.screen, Screen::None);
    assert_eq!(cancelled.download, DownloadState::None);
    assert!(!cancelled.acted);
    assert_eq!(cancelled.message, message(Status::Cancelled));

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::Cancelled);
    assert_eq!(status.screen, Screen::None);
}

/// B1: a repeat stop after a stop cancelled during its close still reports the download requested
/// before it, with the warning variant of the stopped message.
#[tokio::test]
async fn repeat_stop_after_cancelled_stop_keeps_requested_unverified_download() {
    let (engine, state) = make_engine();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download: observe
        st.run_steps.push_back(click_ok(Some(false)));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::DownloadRequestedUnverified);
    state.lock().unwrap().close_gate = Some(gate_rx);

    // The gated close holds stop open; the timeout drops it the way a client cancel would.
    let stop = tokio::time::timeout(
        Duration::from_millis(50),
        engine.handle(params(Action::Stop)),
    )
    .await;
    assert!(
        stop.is_err(),
        "stop must still be waiting on the gated close"
    );
    assert_eq!(state.lock().unwrap().closes, 1);

    let cancelled = engine.cancelled();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(cancelled.screen, Screen::None);
    assert_eq!(cancelled.download, DownloadState::RequestedUnverified);
    assert!(!cancelled.acted);

    let repeat = engine.handle(params(Action::Stop)).await;
    assert_eq!(repeat.status, Status::Stopped);
    assert_eq!(repeat.screen, Screen::None);
    assert_eq!(repeat.download, DownloadState::RequestedUnverified);
    assert!(!repeat.acted);
    assert_eq!(
        repeat.message,
        message_for(Status::Stopped, DownloadState::RequestedUnverified)
    );
    assert!(repeat.message.contains("não prova que o arquivo foi salvo"));
}

/// B1: a repeat stop after a start cancelled during launch (before any session is stored) still
/// reports the observed download of the last session.
#[tokio::test]
async fn repeat_stop_after_cancelled_start_during_launch_keeps_observed_download() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    // Kept alive so the blocked launch waits instead of finishing; the cancel drops it with the call.
    let (_gate_tx, gate_rx) = oneshot::channel::<()>();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download: observe
        st.run_steps.push_back(click_ok(Some(true)));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let dl = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(dl.status, Status::DownloadObserved);
    let stop = engine.handle(params(Action::Stop)).await;
    assert_eq!(stop.download, DownloadState::Observed);

    state
        .lock()
        .unwrap()
        .launch_blocks
        .push_back(FakeOpenBlock {
            started_tx,
            gate_rx,
        });
    {
        let start_fut = engine.handle(params(Action::Start));
        tokio::pin!(start_fut);
        tokio::select! {
            _ = &mut start_fut => panic!("start finished before launch was gated"),
            _ = started_rx => {}
        }
        // Dropping start_fut cancels the call during launch, before the session is stored.
    }
    assert_eq!(state.lock().unwrap().launches, 2);

    let cancelled = engine.cancelled();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(cancelled.screen, Screen::None);
    assert_eq!(cancelled.download, DownloadState::Observed);
    assert!(!cancelled.acted);

    let repeat = engine.handle(params(Action::Stop)).await;
    assert_eq!(repeat.status, Status::Stopped);
    assert_eq!(repeat.screen, Screen::None);
    assert_eq!(repeat.download, DownloadState::Observed);
    assert!(!repeat.acted);
    assert_eq!(
        repeat.message,
        message_for(Status::Stopped, DownloadState::Observed)
    );
    assert_eq!(state.lock().unwrap().closes, 1);
}

/// U5: a cancel after the click was requested keeps the download; later calls never click again and
/// a resume that returns early republishes Cancelled, not the status from before the click.
#[tokio::test]
async fn cancel_after_click_requested_keeps_the_download_and_never_clicks_twice() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download: observe
        st.run_steps.push_back(FakeRunStep {
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
            ..click_ok(Some(false))
        });
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    {
        let dl_fut = engine.handle(download_params(Choice::VinculosContribuicoes, false));
        tokio::pin!(dl_fut);
        tokio::select! {
            _ = &mut dl_fut => panic!("download finished before the click gate"),
            _ = started_rx => {}
        }
        // Dropping dl_fut here simulates the client cancelling while the click is in flight.
    }

    let cancelled = engine.cancelled();
    assert_eq!(cancelled.status, Status::Cancelled);
    assert_eq!(cancelled.screen, Screen::Choices);
    assert_eq!(cancelled.download, DownloadState::RequestedUnverified);
    assert!(!cancelled.acted);
    assert_eq!(
        cancelled.message,
        message_for(Status::Cancelled, DownloadState::RequestedUnverified)
    );
    assert!(cancelled.message.contains("pode ter acontecido"));

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::Cancelled);
    assert_eq!(status.download, DownloadState::RequestedUnverified);

    let again = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(again.status, Status::DownloadAlreadyRequested);
    assert_eq!(again.download, DownloadState::RequestedUnverified);
    assert!(!again.acted);

    // The early return in resume must not bring back the status from before the click.
    let resume = engine.handle(params(Action::Resume)).await;
    assert_eq!(resume.status, Status::DownloadAlreadyRequested);
    assert_eq!(resume.download, DownloadState::RequestedUnverified);
    assert!(!resume.acted);
    let after = engine.handle(params(Action::Status)).await;
    assert_eq!(after.status, Status::Cancelled);

    let st = state.lock().unwrap();
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoes),
        1
    );
}

/// U6: a cancel that arrives while another call holds the session lock answers Cancelled but must not
/// overwrite the state that the other call publishes.
#[tokio::test]
async fn cancelled_while_another_call_holds_the_lock_does_not_overwrite_its_state() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(FakeRunStep {
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
            ..obs_choices()
        }); // resume, blocked while it holds the lock
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let engine_bg = engine.clone();
    let bg_fut = tokio::spawn(async move { engine_bg.handle(params(Action::Resume)).await });
    started_rx.await.unwrap();

    let during = engine.cancelled();
    assert_eq!(during.status, Status::Cancelled);
    assert_eq!(during.screen, Screen::Choices);
    assert_eq!(during.download, DownloadState::None);
    assert!(!during.acted);

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::ChoiceRequired);

    let _ = gate_tx.send(());
    let bg_res = bg_fut.await.unwrap();
    assert_eq!(bg_res.status, Status::ChoiceRequired);

    let after = engine.handle(params(Action::Status)).await;
    assert_eq!(after.status, Status::ChoiceRequired);
    assert_ne!(after.status, Status::Cancelled);
}

/// U7: the new texts name the viewer window and the earlier session, and no message mentions a keyboard shortcut.
#[test]
fn new_download_texts_name_the_viewer_window_and_never_mention_shortcuts() {
    let requested = message(Status::DownloadRequestedUnverified);
    assert!(requested.contains("visualizador"));
    assert!(requested.contains("Deixe essa janela aberta"));
    assert!(message(Status::DownloadAlreadyRequested).contains("sessão anterior"));
    assert!(message(Status::DownloadObserved).contains("Só chame action stop"));
    assert!(
        message(Status::SalaryConsentUnavailable)
            .contains("Deixe a janela aberta até ele terminar")
    );

    let every = [
        Status::NotStarted,
        Status::BrowserUnavailable,
        Status::Busy,
        Status::InvalidRequest,
        Status::SignInRequired,
        Status::SessionExpired,
        Status::ChoiceRequired,
        Status::SalaryConfirmationRequired,
        Status::SalaryConsentDeclined,
        Status::SalaryConsentUnavailable,
        Status::ChoiceNotReady,
        Status::DownloadObserved,
        Status::DownloadRequestedUnverified,
        Status::DownloadAlreadyRequested,
        Status::AmbiguousControl,
        Status::UnrecognizedScreen,
        Status::UntrustedOrigin,
        Status::TabLost,
        Status::TimedOut,
        Status::Failed,
        Status::Stopped,
        Status::Cancelled,
    ];
    let mut texts: Vec<&str> = every.iter().map(|s| message(*s)).collect();
    for download in [DownloadState::RequestedUnverified, DownloadState::Observed] {
        texts.push(message_for(Status::Stopped, download));
        texts.push(message_for(Status::Cancelled, download));
    }
    for text in texts {
        assert!(!text.contains("Ctrl"), "shortcut mention in: {text}");
    }
}

#[test]
fn cancelled_and_stopped_wire_names_and_messages() {
    assert_eq!(
        serde_json::to_value(Status::Cancelled).unwrap(),
        json!("cancelled")
    );
    assert!(message(Status::Stopped).contains("pediu ao navegador para fechar a janela"));
    assert!(!message(Status::Stopped).contains("foi fechada"));
    assert!(message(Status::Stopped).contains("Nenhum download foi pedido"));
    assert!(!message(Status::Stopped).contains("repetir"));
    assert!(
        message_for(Status::Stopped, DownloadState::Observed).contains("Não abra uma nova sessão")
    );
}

#[tokio::test]
async fn cancelled_start_does_not_report_failed_status() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    state.lock().unwrap().run_steps.push_back(FakeRunStep {
        result: Ok(RunOutput {
            value: json!({ "o": "sign_in" }),
            drift_blocked: false,
        }),
        started_tx: Some(started_tx),
        gate_rx: Some(gate_rx),
    });

    {
        let start_fut = engine.handle(params(Action::Start));
        tokio::pin!(start_fut);
        tokio::select! {
            _ = &mut start_fut => panic!("start finished before gate"),
            _ = started_rx => {}
        }
        // Dropping start_fut simulates a client cancel before the first observation returns.
    }

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::NotStarted);
    assert_ne!(status.status, Status::Failed);
}

#[tokio::test]
async fn cancelled_start_before_open_completes_is_reopened_by_next_start() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    // Kept alive so the blocked open waits instead of failing; the cancel drops it with the call.
    let (_gate_tx, gate_rx) = oneshot::channel::<()>();
    {
        let mut st = state.lock().unwrap();
        st.open_blocks.push_back(FakeOpenBlock {
            started_tx,
            gate_rx,
        });
        st.run_steps.push_back(obs_choices());
    }

    {
        let start_fut = engine.handle(params(Action::Start));
        tokio::pin!(start_fut);
        tokio::select! {
            _ = &mut start_fut => panic!("start finished before open was gated"),
            _ = started_rx => {}
        }
        // Dropping start_fut cancels the call after the session is stored and before open resolves.
    }
    assert_eq!(state.lock().unwrap().opens.len(), 1);

    let next = engine.handle(params(Action::Start)).await;
    assert_ne!(next.status, Status::TabLost);
    assert_eq!(next.status, Status::ChoiceRequired);
    assert!(next.acted, "the reopen is an action of this call");

    let st = state.lock().unwrap();
    assert_eq!(st.opens.len(), 2, "the next start must open the tab again");
    assert_eq!(st.launches, 1, "the same driver is reused, not relaunched");
    assert_eq!(
        st.closes, 0,
        "the unopened session must not be closed by the retry"
    );
    assert_eq!(st.runs, vec![RecordedScript::Observe]);
}

#[tokio::test]
async fn cancelled_start_before_open_completes_is_reopened_by_next_resume() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel::<()>();
    {
        let mut st = state.lock().unwrap();
        st.open_blocks.push_back(FakeOpenBlock {
            started_tx,
            gate_rx,
        });
        st.run_steps.push_back(obs_choices());
    }

    {
        let start_fut = engine.handle(params(Action::Start));
        tokio::pin!(start_fut);
        tokio::select! {
            _ = &mut start_fut => panic!("start finished before open was gated"),
            _ = started_rx => {}
        }
    }
    assert_eq!(state.lock().unwrap().opens.len(), 1);

    // Download before the tab is opened must return ChoiceNotReady without touching driver or Zenity.
    let early_dl = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(early_dl.status, Status::ChoiceNotReady);
    assert_eq!(early_dl.screen, Screen::None);
    assert_eq!(early_dl.download, DownloadState::None);
    assert!(!early_dl.acted);
    assert!(state.lock().unwrap().runs.is_empty());

    // Resume on an unopened session must reopen on the same driver.
    let next = engine.handle(params(Action::Resume)).await;
    assert_eq!(next.status, Status::ChoiceRequired);
    assert_eq!(next.screen, Screen::Choices);
    assert!(next.acted, "the reopen is an action of this call");

    let st = state.lock().unwrap();
    assert_eq!(st.opens.len(), 2, "resume must reopen the unopened tab");
    assert_eq!(st.launches, 1, "the same driver is reused, not relaunched");
    assert_eq!(
        st.closes, 0,
        "the unopened session must not be closed by the retry"
    );
    assert_eq!(st.runs, vec![RecordedScript::Observe]);
}

#[tokio::test]
async fn untrusted_target_click_in_resume_is_refused_and_acts_nothing() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_sign_in());
        st.run_steps.push_back(obs_portal(0, 1, 0, 0, 0, 0, 0));
        st.run_steps.push_back(click_untrusted_target());
    }

    // Start acts (opens the tab) and stops on the sign-in page.
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::SignInRequired
    );

    let r = engine.handle(params(Action::Resume)).await;
    assert_eq!(
        r,
        AutomationResult {
            status: Status::UntrustedOrigin,
            screen: Screen::Untrusted,
            download: DownloadState::None,
            acted: false,
            message: message(Status::UntrustedOrigin),
        }
    );
    let st = state.lock().unwrap();
    assert_eq!(
        st.runs,
        vec![
            RecordedScript::Observe,
            RecordedScript::Observe,
            RecordedScript::ClickShortcut,
        ]
    );
}

#[tokio::test]
async fn untrusted_choice_target_is_refused_and_the_download_stays_requestable() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_untrusted_target());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(true)));
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let refused = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(
        refused,
        AutomationResult {
            status: Status::UntrustedOrigin,
            screen: Screen::Untrusted,
            download: DownloadState::None,
            acted: false,
            message: message(Status::UntrustedOrigin),
        }
    );
    assert_eq!(
        engine.handle(params(Action::Status)).await.download,
        DownloadState::None,
        "a refused click must not leave the choice latched"
    );

    // The latch was restored, so the same choice can be requested again and it clicks once.
    let retry = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(retry.status, Status::DownloadObserved);
    assert_eq!(retry.download, DownloadState::Observed);
    assert!(retry.acted);
    assert_eq!(
        state.lock().unwrap().runs.last(),
        Some(&RecordedScript::ClickChoice(Choice::VinculosContribuicoes))
    );
}

#[tokio::test]
async fn download_latch_survives_stop_and_start_and_resume() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // download observe
        st.run_steps.push_back(click_ok(Some(false)));
        st.run_steps.push_back(obs_choices()); // start after stop
        st.run_steps.push_back(obs_choices()); // resume
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let first = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(first.status, Status::DownloadRequestedUnverified);

    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Stopped
    );
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    assert_eq!(
        engine.handle(params(Action::Resume)).await.status,
        Status::ChoiceRequired
    );

    let again = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(again.status, Status::DownloadAlreadyRequested);
    assert_eq!(again.download, DownloadState::RequestedUnverified);
    assert!(!again.acted);

    let st = state.lock().unwrap();
    let clicks = st
        .runs
        .iter()
        .filter(|r| matches!(r, RecordedScript::ClickChoice(_)))
        .count();
    assert_eq!(clicks, 1);
    assert_eq!(st.opens.len(), 2);
}

#[tokio::test]
async fn different_choice_is_allowed_once_in_a_new_session() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(false)));
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(click_ok(Some(true)));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    assert_eq!(
        engine
            .handle(download_params(Choice::VinculosContribuicoes, false))
            .await
            .status,
        Status::DownloadRequestedUnverified
    );

    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Stopped
    );
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    // A different choice in the new session is a new request.
    let other = engine
        .handle(download_params(Choice::ContribuicoesAnoCivil, false))
        .await;
    assert_eq!(other.status, Status::DownloadObserved);
    assert_eq!(other.download, DownloadState::Observed);
    assert!(other.acted);

    // Then the session is sticky: no third click in it.
    let sticky = engine
        .handle(download_params(Choice::ContribuicoesAnoCivil, false))
        .await;
    assert_eq!(sticky.status, Status::DownloadAlreadyRequested);
    assert!(!sticky.acted);

    let st = state.lock().unwrap();
    let clicks: Vec<_> = st
        .runs
        .iter()
        .filter_map(|r| match r {
            RecordedScript::ClickChoice(c) => Some(*c),
            _ => None,
        })
        .collect();
    assert_eq!(
        clicks,
        vec![Choice::VinculosContribuicoes, Choice::ContribuicoesAnoCivil]
    );
}

#[tokio::test]
async fn tab_lost_during_click_keeps_the_latch_for_the_same_choice() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // first download: observe
        st.confirm_steps.push_back(approve_next());
        st.run_steps.push_back(obs_choices()); // first download: re-observe after Sim
        st.run_steps
            .push_back(FakeRunStep::err(DriveError::TabLost));
        st.run_steps.push_back(obs_choices()); // start after TabLost
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let lost = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(lost.status, Status::TabLost);
    assert!(lost.acted);
    assert_eq!(
        engine.handle(params(Action::Status)).await.status,
        Status::NotStarted
    );

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let retry = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(retry.status, Status::DownloadAlreadyRequested);
    assert_eq!(retry.download, DownloadState::RequestedUnverified);
    assert!(!retry.acted);

    let st = state.lock().unwrap();
    let clicks = st
        .runs
        .iter()
        .filter(|r| matches!(r, RecordedScript::ClickChoice(_)))
        .count();
    assert_eq!(clicks, 1);
    let confirms = st
        .runs
        .iter()
        .filter(|r| **r == RecordedScript::Confirm)
        .count();
    assert_eq!(
        confirms, 1,
        "latch must reject before spawning Zenity again"
    );
}

#[tokio::test]
async fn status_answers_from_snapshot_while_another_call_holds_the_lock() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(FakeRunStep {
            result: Ok(RunOutput {
                value: json!({
                    "o": "portal",
                    "c": { "entrar": 0, "shortcut": 0, "search": 0, "baixar": 0, "vc": 1, "vcr": 1, "ano": 1 }
                }),
                drift_blocked: false,
            }),
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    // A resume now blocks inside its observation, holding the session lock.
    let engine_bg = engine.clone();
    let bg_fut = tokio::spawn(async move { engine_bg.handle(params(Action::Resume)).await });
    started_rx.await.unwrap();

    let status = engine.handle(params(Action::Status)).await;
    assert_eq!(status.status, Status::ChoiceRequired);
    assert_eq!(status.screen, Screen::Choices);
    assert_eq!(status.download, DownloadState::None);
    assert!(!status.acted);

    // Actions still refuse to run concurrently.
    let busy_resume = engine.handle(params(Action::Resume)).await;
    assert_eq!(busy_resume.status, Status::Busy);
    assert!(!busy_resume.acted);
    let busy_download = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(busy_download.status, Status::Busy);
    assert!(!busy_download.acted);

    let _ = gate_tx.send(());
    let bg_res = bg_fut.await.unwrap();
    assert_eq!(bg_res.status, Status::ChoiceRequired);
    assert!(!bg_res.acted);
    assert_eq!(state.lock().unwrap().runs.len(), 2);
}

#[tokio::test]
async fn consent_declined_and_unavailable_never_set_process_download_latch() {
    for (answer, expected) in [
        (SalaryConsent::Declined, Status::SalaryConsentDeclined),
        (SalaryConsent::Unavailable, Status::SalaryConsentUnavailable),
    ] {
        let (engine, state) = make_engine();
        {
            let mut st = state.lock().unwrap();
            st.run_steps.push_back(obs_choices()); // session 1 start
            st.run_steps.push_back(obs_choices()); // session 1 download observe
            st.confirm_steps.push_back(answer_next(answer));
            st.run_steps.push_back(obs_choices()); // session 2 start
            st.run_steps.push_back(obs_choices()); // session 2 download observe
            st.confirm_steps.push_back(approve_next());
            st.run_steps.push_back(obs_choices()); // session 2 post-consent observe
            st.run_steps.push_back(click_ok(Some(true)));
        }

        assert_eq!(
            engine.handle(params(Action::Start)).await.status,
            Status::ChoiceRequired,
            "{answer:?}"
        );
        let denied = engine
            .handle(download_params(
                Choice::VinculosContribuicoesRemuneracoes,
                true,
            ))
            .await;
        assert_eq!(denied.status, expected, "{answer:?}");
        assert_eq!(denied.download, DownloadState::None, "{answer:?}");
        assert!(!denied.acted, "{answer:?}");

        assert_eq!(
            engine.handle(params(Action::Stop)).await.status,
            Status::Stopped,
            "{answer:?}"
        );
        assert_eq!(
            engine.handle(params(Action::Start)).await.status,
            Status::ChoiceRequired,
            "{answer:?}"
        );

        let approved = engine
            .handle(download_params(
                Choice::VinculosContribuicoesRemuneracoes,
                true,
            ))
            .await;
        assert_eq!(approved.status, Status::DownloadObserved, "{answer:?}");
        assert_eq!(approved.download, DownloadState::Observed, "{answer:?}");
        assert!(approved.acted, "{answer:?}");

        let st = state.lock().unwrap();
        assert_eq!(
            st.runs
                .iter()
                .filter(|r| **r == RecordedScript::Confirm)
                .count(),
            2,
            "{answer:?}"
        );
        assert_eq!(
            click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
            1,
            "{answer:?}"
        );
    }
}

#[tokio::test]
async fn latched_salary_choice_across_stop_start_skips_observe_and_zenity() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // session 1 start
        st.run_steps.push_back(obs_choices()); // session 1 download observe
        st.confirm_steps.push_back(approve_next());
        st.run_steps.push_back(obs_choices()); // session 1 post-consent observe
        st.run_steps.push_back(click_ok(Some(false)));
        st.run_steps.push_back(obs_choices()); // session 2 start
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    let first = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(first.status, Status::DownloadRequestedUnverified);
    assert!(first.acted);

    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Stopped
    );
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let runs_before_repeat = state.lock().unwrap().runs.len();
    let repeat = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(repeat.status, Status::DownloadAlreadyRequested);
    assert_eq!(repeat.download, DownloadState::RequestedUnverified);
    assert!(!repeat.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs.len(),
        runs_before_repeat,
        "latch hit must skip Observe, Zenity, and ClickChoice"
    );
    assert_eq!(
        st.runs
            .iter()
            .filter(|r| **r == RecordedScript::Confirm)
            .count(),
        1
    );
}

#[tokio::test]
async fn cross_session_latch_hit_on_choice_a_does_not_block_choice_b() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // session 1 start
        st.run_steps.push_back(obs_choices()); // session 1 download(A) observe
        st.run_steps.push_back(click_ok(Some(false)));
        st.run_steps.push_back(obs_choices()); // session 2 start
        st.run_steps.push_back(obs_choices()); // session 2 download(B) observe
        st.run_steps.push_back(click_ok(Some(true)));
    }

    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );
    assert_eq!(
        engine
            .handle(download_params(Choice::VinculosContribuicoes, false))
            .await
            .status,
        Status::DownloadRequestedUnverified
    );
    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Stopped
    );
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    // Repeating Choice A in session 2 is refused via the process latch, without mutating session 2.
    let refused_a = engine
        .handle(download_params(Choice::VinculosContribuicoes, false))
        .await;
    assert_eq!(refused_a.status, Status::DownloadAlreadyRequested);
    assert_eq!(refused_a.download, DownloadState::RequestedUnverified);
    assert!(!refused_a.acted);

    // Snapshot for session 2 remains truthful (ChoiceRequired, DownloadState::None).
    let snap = engine.handle(params(Action::Status)).await;
    assert_eq!(snap.status, Status::ChoiceRequired);
    assert_eq!(snap.screen, Screen::Choices);
    assert_eq!(snap.download, DownloadState::None);

    // Choice B in session 2 still succeeds once.
    let ok_b = engine
        .handle(download_params(Choice::ContribuicoesAnoCivil, false))
        .await;
    assert_eq!(ok_b.status, Status::DownloadObserved);
    assert_eq!(ok_b.download, DownloadState::Observed);
    assert!(ok_b.acted);

    let clicks: Vec<_> = state
        .lock()
        .unwrap()
        .runs
        .iter()
        .filter_map(|r| match r {
            RecordedScript::ClickChoice(c) => Some(*c),
            _ => None,
        })
        .collect();
    assert_eq!(
        clicks,
        vec![Choice::VinculosContribuicoes, Choice::ContribuicoesAnoCivil]
    );
}

#[tokio::test]
async fn lock_free_status_during_open_consent_and_after_declined() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices());
        st.run_steps.push_back(obs_choices());
        st.confirm_steps.push_back(FakeConfirmStep {
            answer: SalaryConsent::Declined,
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let engine_bg = engine.clone();
    let bg = tokio::spawn(async move {
        engine_bg
            .handle(download_params(
                Choice::VinculosContribuicoesRemuneracoes,
                true,
            ))
            .await
    });
    started_rx.await.unwrap();

    let during = engine.handle(params(Action::Status)).await;
    assert_eq!(during.status, Status::ChoiceRequired);
    assert_eq!(during.screen, Screen::Choices);
    assert_eq!(during.download, DownloadState::None);
    assert!(!during.acted);

    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Busy
    );
    assert_eq!(
        engine.handle(params(Action::Resume)).await.status,
        Status::Busy
    );
    assert_eq!(
        engine
            .handle(download_params(Choice::VinculosContribuicoes, false))
            .await
            .status,
        Status::Busy
    );

    let _ = gate_tx.send(());
    let bg_res = bg.await.unwrap();
    assert_eq!(bg_res.status, Status::SalaryConsentDeclined);

    let after = engine.handle(params(Action::Status)).await;
    assert_eq!(after.status, Status::SalaryConsentDeclined);
    assert_eq!(after.screen, Screen::Choices);
    assert_eq!(after.download, DownloadState::None);
}

#[tokio::test]
async fn cancellation_during_open_consent_leaves_latch_empty_and_next_download_asks_again() {
    let (engine, state) = make_engine();
    let (started_tx, started_rx) = oneshot::channel();
    let (_gate_tx, gate_rx) = oneshot::channel();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // session 1 start
        st.run_steps.push_back(obs_choices()); // cancelled download: observe
        st.confirm_steps.push_back(FakeConfirmStep {
            answer: SalaryConsent::Approved,
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
        });
        st.run_steps.push_back(obs_choices()); // session 2 start after stop
        st.run_steps.push_back(obs_choices()); // session 2 download: observe
        st.confirm_steps.push_back(approve_next());
        st.run_steps.push_back(obs_choices()); // session 2 post-consent observe
        st.run_steps.push_back(click_ok(Some(true)));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    {
        let dl_fut = engine.handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ));
        tokio::pin!(dl_fut);
        tokio::select! {
            _ = &mut dl_fut => panic!("download finished while consent was gated"),
            _ = started_rx => {}
        }
        let c = engine.cancelled();
        assert_eq!(c.status, Status::Cancelled);
        assert_eq!(c.screen, Screen::Choices);
        assert_eq!(c.download, DownloadState::None);
        assert!(!c.acted);
    }

    // Even across Stop -> Start, the process latch must be empty.
    assert_eq!(
        engine.handle(params(Action::Stop)).await.status,
        Status::Stopped
    );
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let next = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(next.status, Status::DownloadObserved);
    assert_eq!(next.download, DownloadState::Observed);
    assert!(next.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs
            .iter()
            .filter(|r| **r == RecordedScript::Confirm)
            .count(),
        2
    );
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
        1
    );
}

#[tokio::test]
async fn untrusted_target_on_salary_choice_clears_latch_and_never_caches_consent() {
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_choices()); // start
        st.run_steps.push_back(obs_choices()); // 1st download: observe
        st.confirm_steps.push_back(approve_next());
        st.run_steps.push_back(obs_choices()); // 1st download: post-consent observe
        st.run_steps.push_back(click_untrusted_target());
        st.run_steps.push_back(obs_choices()); // resume back to Choices
        st.run_steps.push_back(obs_choices()); // 2nd download: observe
        st.confirm_steps.push_back(approve_next());
        st.run_steps.push_back(obs_choices()); // 2nd download: post-consent observe
        st.run_steps.push_back(click_ok(Some(true)));
    }
    assert_eq!(
        engine.handle(params(Action::Start)).await.status,
        Status::ChoiceRequired
    );

    let refused = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(refused.status, Status::UntrustedOrigin);
    assert_eq!(refused.screen, Screen::Untrusted);
    assert_eq!(refused.download, DownloadState::None);
    assert!(!refused.acted);

    assert_eq!(
        engine.handle(params(Action::Resume)).await.status,
        Status::ChoiceRequired
    );

    let ok = engine
        .handle(download_params(
            Choice::VinculosContribuicoesRemuneracoes,
            true,
        ))
        .await;
    assert_eq!(ok.status, Status::DownloadObserved);
    assert_eq!(ok.download, DownloadState::Observed);
    assert!(ok.acted);

    let st = state.lock().unwrap();
    assert_eq!(
        st.runs
            .iter()
            .filter(|r| **r == RecordedScript::Confirm)
            .count(),
        2,
        "consent must never be cached after UntrustedTarget"
    );
    assert_eq!(
        click_choice_count(&st.runs, Choice::VinculosContribuicoesRemuneracoes),
        2
    );
}
