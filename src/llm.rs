use std::{sync::Arc, time::Duration};

use anyhow::{Context, bail, ensure};
use eventsource_stream::Eventsource;
use reqwest::Response;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::mpsc::{self, error::TryRecvError},
    task::JoinHandle,
};
use tokio_stream::StreamExt;

pub(crate) const URL: &str = "https://bhargavs-mac-studio.tail8bceb6.ts.net/v1";
const DEFAULT_MODEL: &str = "mlx-community--Inkling-2-Mini-oQ4e-mtp";

// model stuff
#[derive(Serialize, Deserialize)]
pub(crate) struct Model {
    pub id: String,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct ModelList {
    pub data: Vec<Model>,
    pub selected: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    User,
    Assistant,
    System,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<&'a Message>,
    stream: bool,
}

// tokio-related structs
pub(crate) enum Command {
    Chat {
        model: String,
        message: Arc<Message>,
    },
}

pub(crate) enum Event {
    Models(Vec<Model>),
    ModelError(String),
    Delta(String),
    Finished,
    ChatError(String),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Turn {
    pub user: Arc<Message>,
    pub reply: String,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Client {
    pub model_list: ModelList,
    pub turns: Vec<Turn>,
    pub model_error: Option<String>,
    pub history: Vec<Arc<Message>>,
    #[serde(skip)]
    events_tx: mpsc::Sender<Event>,
    #[serde(skip)]
    events_rx: mpsc::Receiver<Event>,
    #[serde(skip)]
    http: reqwest::Client,
}

impl Default for Client {
    fn default() -> Self {
        let (events_tx, events_rx) = mpsc::channel(64);
        Self {
            model_list: Default::default(),
            turns: Default::default(),
            model_error: Default::default(),
            history: Default::default(),
            events_tx,
            events_rx,
            http: Default::default(),
        }
    }
}

impl Client {
    pub fn new() -> Self {
        let (events_tx, events_rx) = mpsc::channel(64);

        Self {
            model_list: ModelList {
                ..Default::default()
            },
            turns: Vec::new(),
            history: Vec::new(),
            model_error: None,
            http: reqwest::Client::new(),
            events_tx,
            events_rx,
        }
    }

    pub fn submit(&mut self, text: &str) -> anyhow::Result<JoinHandle<anyhow::Result<()>>> {
        ensure!(!text.trim().is_empty(), "Enter a message");

        let model = self.model_list.selected.clone().context("Select a model")?;
        let message = Arc::new(Message {
            role: Role::User,
            content: text.to_owned(),
        });

        let history = self.history.clone();
        let http = self.http.clone();
        let tx = self.events_tx.clone();

        self.turns.push(Turn {
            user: Arc::clone(&message),
            reply: String::new(),
            error: None,
        });

        Ok(tokio::spawn(async move {
            let result: anyhow::Result<()> = async {
                let response = stream_reply(&http, &model, &history, &message).await?;
                let events = response.bytes_stream().eventsource();
                tokio::pin!(events);

                while let Some(event) = events.next().await {
                    let data = event?.data;
                    if data.trim() == "[DONE]" {
                        return Ok(());
                    }

                    let chunk: Chunk = serde_json::from_str(&data)
                        .with_context(|| format!("Invalid chat stream event: {data}"))?;

                    if let Some(text) = chunk
                        .choices
                        .into_iter()
                        .next()
                        .and_then(|choice| choice.delta.content)
                        .filter(|text| !text.is_empty())
                    {
                        tx.send(Event::Delta(text))
                            .await
                            .context("UI receiver closed")?;
                    }
                }

                bail!("Chat stream ended before [DONE]")
            }
            .await;

            let terminal = match &result {
                Ok(()) => Event::Finished,
                Err(error) => Event::ChatError(format!("{error:#}")),
            };
            tx.send(terminal).await.context("UI receiver closed")?;
            result
        }))
    }

    pub fn poll(&mut self) {
        let event = match self.events_rx.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                if let Some(turn) = self.turns.last_mut() {
                    turn.error = Some("Backend stopped".into());
                }
                return;
            }
        };

        match event {
            Event::Models(models) => {
                let previous = self.model_list.selected.as_deref();
                let selected = models
                    .iter()
                    .find(|m| Some(m.id.as_str()) == previous)
                    .or_else(|| models.iter().find(|m| m.id == DEFAULT_MODEL))
                    .map(|m| m.id.clone());

                self.model_list = ModelList {
                    data: models,
                    selected,
                };
                self.model_error = None;
            }
            Event::ModelError(error) => self.model_error = Some(error),
            Event::Delta(text) => {
                if let Some(turn) = self.turns.last_mut() {
                    turn.reply.push_str(&text);
                }
            }
            Event::Finished => {}
            Event::ChatError(error) => {
                if let Some(turn) = self.turns.last_mut() {
                    turn.error = Some("Backend stopped".into());
                }
            }
        }
    }

    pub fn refresh_models(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        let request = self
            .http
            .get(format!("{URL}/models"))
            .timeout(Duration::from_secs(15));
        let tx = self.events_tx.clone();

        async move {
            let result: anyhow::Result<ModelList> = async {
                let response = request.send().await?;
                let status = response.status();
                if !status.is_success() {
                    bail!("HTTP {status}: {}", response.text().await?);
                }
                Ok(response.json().await?)
            }
            .await;

            let event = match result {
                Ok(models) => Event::Models(models.data),
                Err(err) => Event::ModelError(err.to_string()),
            };
            let _ = tx.send(event).await;
        }
    }
}

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Delta,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
}

#[derive(Clone)]
struct UiEvents {
    tx: mpsc::Sender<Event>,
    ctx: egui::Context,
}

impl UiEvents {
    async fn send(&self, event: Event) -> anyhow::Result<()> {
        self.tx.send(event).await.context("UI receiver closed")?;
        self.ctx.request_repaint();
        Ok(())
    }
}

// pub(crate) async fn send(
//     mut commands: mpsc::Receiver<Command>,
//     events: mpsc::Sender<Event>,
//     ctx: egui::Context,
// ) {
//     let http = reqwest::Client::new();
//     let ui = UiEvents { tx: events, ctx };
//     // let discovery = tokio::spawn(discover_models(http.clone(), ui.clone()));
//     let mut history: Vec<Arc<Message>> = Vec::new();

//     while let Some(command) = commands.recv().await {
//         match command {
//             Command::Chat { model, message } => {
//                 let result = stream_reply(&http, &model, &history, &message, &ui).await;

//                 let event = match result {
//                     Ok(reply) => {
//                         history.push(message);
//                         history.push(Arc::new(Message {
//                             role: Role::Assistant,
//                             content: reply,
//                         }));
//                         Event::Finished
//                     }
//                     Err(error) => Event::ChatError(format!("{error:#}")),
//                 };

//                 if ui.send(event).await.is_err() {
//                     break;
//                 }
//             }
//         }
//     }

//     // discovery.abort();
// }

async fn stream_reply(
    http: &reqwest::Client,
    model: &str,
    history: &[Arc<Message>],
    message: &Message,
) -> anyhow::Result<Response> {
    let mut messages: Vec<&Message> = history.iter().map(Arc::as_ref).collect();
    messages.push(message);

    let response = http
        .post(format!("{URL}/chat/completions"))
        .json(&ChatRequest {
            model,
            messages,
            stream: true,
        })
        .send()
        .await?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await?;
        bail!("HTTP {status}: {body}")
    }
    Ok(response)
}
