use anyhow::{Context, Error};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio_stream::{Stream, StreamExt};

const URL: &str = "https://bhargavs-mac-studio.tail8bceb6.ts.net/v1";

#[derive(serde::Deserialize, Debug, Default, Clone)]
struct ModelList {
    data: Vec<Model>,
}

impl std::ops::Deref for ModelList {
    type Target = [Model];

    fn deref(&self) -> &[Model] {
        &self.data
    }
}

#[derive(serde::Deserialize, Debug, Clone)]
pub struct Model {
    id: String,
}

impl std::ops::Deref for Model {
    type Target = str;

    fn deref(&self) -> &str {
        &self.id
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<&'a Message>,
}

#[derive(serde::Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(serde::Deserialize)]
struct Choice {
    message: Message,
}

pub struct Client {
    selected_model_index: Option<usize>,
    http_client: reqwest::Client,
    pub available_models: Vec<Model>,
    pub messages: Vec<Message>,
}

enum Command {
    Chat { message: Message },
}

impl Client {
    pub fn new() -> Self {
        Self {
            selected_model_index: None,
            available_models: Vec::default(),
            http_client: reqwest::Client::new(),
            messages: Vec::default(),
        }
    }

    // Client field: available_models: Vec<Model>

    pub async fn load_models(&mut self) -> Result<(), reqwest::Error> {
        let models: ModelList = self
            .http_client
            .get(format!("{URL}/models"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        self.available_models = models.data;
        self.selected_model_index = None;
        Ok(())
    }

    pub fn select_model(&mut self, model_index: usize) {
        assert!(model_index < self.available_models.len());
        self.selected_model_index = Some(model_index);
    }

    pub async fn chat(
        &mut self,
        message: Message,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        if self.available_models.is_empty() {
            self.load_models().await?;
            let index = self
                .available_models
                .iter()
                .position(|model| model.id == "mlx-community--Inkling-2-Mini-oQ4e-mtp")
                .context("Inkling is missing from /v1/models")?;
            self.select_model(index);
        }

        let index = self.selected_model_index.ok_or("no model selected")?;
        let model = self
            .available_models
            .get(index)
            .ok_or("invalid model index")?;

        let mut messages: Vec<&Message> = self.messages.iter().collect();
        messages.push(&message);

        let response: ChatResponse = self
            .http_client
            .post(format!("{URL}/chat/completions"))
            .json(&ChatRequest {
                model: &model.id,
                messages,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let reply = response
            .choices
            .into_iter()
            .next()
            .ok_or("server returned no chat choices")?
            .message;

        let text = reply.content.clone();
        self.messages.push(message);
        self.messages.push(reply);
        Ok(text)
    }

    pub async fn stream_chat(
        &mut self,
        message: Message,
    ) -> anyhow::Result<impl Stream<Item = anyhow::Result<Bytes>>> {
        if self.available_models.is_empty() {
            self.load_models().await?;
            let index = self
                .available_models
                .iter()
                .position(|model| model.id == "mlx-community--Inkling-2-Mini-oQ4e-mtp")
                .context("Inkling is missing from /v1/models")?;
            self.select_model(index);
        }

        let index = self.selected_model_index.context("no model selected")?;
        let model = self
            .available_models
            .get(index)
            .with_context(|| format!("invalid model index {index}"))?;

        let mut messages: Vec<&Message> = self.messages.iter().collect();
        messages.push(&message);

        let response = self
            .http_client
            .post(format!("{URL}/chat/completions"))
            .json(&serde_json::json!({
                "model": &model.id,
                "messages": messages,
                "stream": true,
            }))
            .send()
            .await
            .context("failed to send chat request")?
            .error_for_status()
            .context("chat endpoint returned an HTTP error")?;

        Ok(response
            .bytes_stream()
            .map(|chunk| chunk.context("failed to read chat stream")))
    }
}

#[tokio::test]
async fn test_models() {
    let mut client = Client::new();
    let _ = client.load_models().await.unwrap();
    println!("{:?}", client.available_models);
}

#[tokio::test]
async fn test_chat() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut client = Client::new();
    client.load_models().await;

    let index = client
        .available_models
        .iter()
        .position(|model| model.id == "mlx-community--Inkling-2-Mini-oQ4e-mtp")
        .ok_or("Inkling is missing from /v1/models")?;
    client.select_model(index);

    let reply = client
        .chat(Message {
            role: Role::User,
            content: "What is the full entry in to be or not to be".into(),
        })
        .await?;

    println!("{reply}");
    assert!(!reply.trim().is_empty(), "expected a nonempty reply");
    assert_eq!(client.messages.len(), 2, "expected both turns in history");
    Ok(())
}

#[tokio::test]
async fn test_stream_chat() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use std::io::{self, Write};

    let mut client = Client::new();
    client.load_models().await?;

    let index = client
        .available_models
        .iter()
        .position(|model| model.id == "mlx-community--Inkling-2-Mini-oQ4e-mtp")
        .ok_or("Inkling is missing from /v1/models")?;
    client.select_model(index);

    let mut response = client
        .stream_chat(Message {
            role: Role::User,
            content: "Count from one to five.".into(),
        })
        .await?;

    let mut body = Vec::new();
    let mut stdout = io::stdout();
    while let Some(chunk) = response.chunk().await? {
        stdout.write_all(&chunk)?;
        stdout.flush()?;
        body.extend_from_slice(&chunk);
    }

    let body = std::str::from_utf8(&body)?;
    assert!(
        body.lines().any(|line| line.trim_end() == "data: [DONE]"),
        "expected the stream to finish with [DONE]"
    );
    Ok(())
}
