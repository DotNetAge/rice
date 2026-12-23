//! 传输层：native（reqwest）与 wasm（fetch）两种实现，按目标平台 cfg 选择。

use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures::Stream;

use crate::context::Cancel;
use crate::error::LlmError;

pub(crate) type ByteStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, LlmError>> + Send>>;

#[async_trait]
pub(crate) trait Transport: Send + Sync {
    async fn post(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        cancel: &Cancel,
        timeout: Duration,
    ) -> Result<ByteStream, LlmError>;
}

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn default_transport() -> Box<dyn Transport> {
    Box::new(native::NativeTransport)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn default_transport() -> Box<dyn Transport> {
    Box::new(wasm::WasmTransport)
}
