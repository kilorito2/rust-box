//! Exposes the HTTP API used by linked devices.

use std::io;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use hyper::{Request, Response};
use rustbox_api::Device;
use rustbox_meta::Store;
use rustbox_storage::Disk;

/// The body of a response.
pub type Body = UnsyncBoxBody<Bytes, io::Error>;

/// Serves the API on top of a catalog and a content store.
pub struct Server {}

#[allow(unused_variables)]
impl Server {
    pub fn new(meta: Arc<Store>, disk: Disk) -> Arc<Server> {
        todo!()
    }
    /// Answers a request. Every failure becomes a response.
    pub async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        todo!()
    }
    /// Lists the linked devices and tells which ones are connected. It blocks.
    pub fn devices(&self) -> rustbox_meta::Result<Vec<Device>> {
        todo!()
    }
    /// Removes the contents no version uses. Returns how much space it freed. It blocks.
    pub fn collect(&self) -> anyhow::Result<u64> {
        todo!()
    }
}
