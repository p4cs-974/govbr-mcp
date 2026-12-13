use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::scripts::{Destinations, Script, Target};
use super::{
    Action, AutomationParams, AutomationResult, Choice, DownloadState, DriveError, Driver, Engine,
    Launch, RunOutput, Screen, Status, message,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordedScript {
    Observe,
    ClickShortcut,
    ClickBaixar,
    SearchCnis,
    ClickChoice(Choice),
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

#[derive(Default)]
struct FakeState {
    launch_results: VecDeque<Result<(), DriveError>>,
    open_results: VecDeque<Result<(), DriveError>>,
    run_steps: VecDeque<FakeRunStep>,
    close_gate: Option<oneshot::Receiver<()>>,
    launches: usize,
    opens: Vec<(String, Vec<String>)>,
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
        let mut st = self.state.lock().unwrap();
        st.opens.push((entry_url.to_string(), allowed.to_vec()));
        let res = st.open_results.pop_front().unwrap_or(Ok(()));
        async move { res }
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
            let mut guard = st.lock().unwrap();
            guard.launches += 1;
            match guard.launch_results.pop_front().unwrap_or(Ok(())) {
                Ok(()) => Ok(FakeDriver {
                    state: Arc::clone(&st),
                }),
                Err(err) => Err(err),
            }
        })
    });
    (Engine::new(launch, test_destinations()), state)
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
        st.run_steps.push_back(click_ok(Some(true)));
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
async fn step_limit_six_iterations_and_single_search_per_call() {
    // 6 iterations of baixar=1 -> Click(Baixar) stops with UnrecognizedScreen.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        for _ in 0..6 {
            st.run_steps.push_back(obs_portal(0, 0, 0, 1, 0, 0, 0));
            st.run_steps.push_back(click_ok(None));
        }
    }
    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(res.status, Status::UnrecognizedScreen);
    assert_eq!(res.screen, Screen::Cnis);
    assert!(res.acted);
    assert_eq!(state.lock().unwrap().runs.len(), 12);

    // SearchCnis runs at most once per call even if search=1 persists.
    let (engine, state) = make_engine();
    {
        let mut st = state.lock().unwrap();
        st.run_steps.push_back(obs_portal(0, 0, 1, 0, 0, 0, 0));
        st.run_steps.push_back(click_ok(None));
        st.run_steps.push_back(obs_portal(0, 0, 1, 0, 0, 0, 0));
    }
    let res = engine.handle(params(Action::Start)).await;
    assert_eq!(res.status, Status::UnrecognizedScreen);
    assert_eq!(res.screen, Screen::Unknown);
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

    let busy_status = engine.handle(params(Action::Status)).await;
    assert_eq!(busy_status.status, Status::Busy);
    assert_eq!(busy_status.screen, Screen::None);
    assert_eq!(busy_status.download, DownloadState::None);
    assert!(!busy_status.acted);

    let busy_resume = engine.handle(params(Action::Resume)).await;
    assert_eq!(busy_resume.status, Status::Busy);
    assert!(!busy_resume.acted);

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
