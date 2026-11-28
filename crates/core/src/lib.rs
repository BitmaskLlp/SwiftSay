use std::{future::Future, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionId(pub u64);

pub struct AudioClip {
    pub wav: Vec<u8>,
    pub duration: Duration,
}

pub trait SpeechProvider {
    type Error;
    fn transcribe(&self, wav: Vec<u8>) -> impl Future<Output = Result<String, Self::Error>>;
}

pub trait Cleaner {
    fn clean(&self, transcript: &str) -> impl Future<Output = String>;
}
