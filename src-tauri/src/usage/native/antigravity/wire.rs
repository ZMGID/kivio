// Only the accounting fields are decoded. Prost skips prompt, reply and tool payloads.
use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub(super) struct Usage {
    #[prost(uint32, tag = "1")]
    pub model_id: u32,
    #[prost(uint64, tag = "2")]
    pub input: u64,
    #[prost(uint64, tag = "3")]
    pub output: u64,
    #[prost(uint64, tag = "4")]
    pub write: u64,
    #[prost(uint64, tag = "5")]
    pub read: u64,
    #[prost(string, tag = "7")]
    pub request: String,
    #[prost(uint64, tag = "9")]
    pub reasoning: u64,
    #[prost(uint64, tag = "10")]
    pub text_output: u64,
    #[prost(string, tag = "11")]
    pub response: String,
    #[prost(string, tag = "12")]
    pub trace: String,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Timestamp {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Retry {
    #[prost(message, optional, tag = "2")]
    pub usage: Option<Usage>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Timing {
    #[prost(message, optional, tag = "4")]
    pub time: Option<Timestamp>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Trajectory {
    #[prost(message, optional, tag = "2")]
    pub time: Option<Timestamp>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct GenerationRow {
    #[prost(message, optional, tag = "1")]
    pub generation: Option<Generation>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Generation {
    #[prost(uint32, tag = "3")]
    pub model_id: u32,
    #[prost(message, optional, tag = "4")]
    pub usage: Option<Usage>,
    #[prost(message, optional, tag = "9")]
    pub timing: Option<Timing>,
    #[prost(message, repeated, tag = "17")]
    pub retries: Vec<Retry>,
    #[prost(string, tag = "19")]
    pub display: String,
    #[prost(string, tag = "21")]
    pub route: String,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct StepModel {
    #[prost(uint32, tag = "1")]
    pub id: u32,
    #[prost(string, tag = "8")]
    pub route: String,
    #[prost(string, tag = "12")]
    pub display: String,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Step {
    #[prost(message, optional, tag = "1")]
    pub start: Option<Timestamp>,
    #[prost(message, optional, tag = "8")]
    pub end: Option<Timestamp>,
    #[prost(message, optional, tag = "9")]
    pub usage: Option<Usage>,
    #[prost(message, optional, tag = "24")]
    pub model: Option<StepModel>,
    #[prost(message, repeated, tag = "28")]
    pub retries: Vec<Retry>,
}
