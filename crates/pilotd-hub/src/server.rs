use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::response::IntoResponse;
use axum::Router;
use hyper::body::Incoming;
use tower::Service;

use crate::api::PeerAddr;

#[derive(Clone)]
pub struct ConnMuxService {
    http: Router,
    grpc: Router,
    peer_addr: SocketAddr,
}

impl ConnMuxService {
    pub fn new(http: Router, grpc: Router, peer_addr: SocketAddr) -> Self {
        Self {
            http,
            grpc,
            peer_addr,
        }
    }
}

impl Service<hyper::Request<Incoming>> for ConnMuxService {
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: hyper::Request<Incoming>) -> Self::Future {
        let is_grpc = req
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.starts_with("application/grpc"))
            .unwrap_or(false)
            && req.uri().path().starts_with("/pilotd.v1.PilotdService/");

        let peer = self.peer_addr;
        if is_grpc {
            let mut grpc = self.grpc.clone();
            Box::pin(async move {
                let (parts, body) = req.into_parts();
                let axum_req = axum::http::Request::from_parts(parts, Body::new(body));
                match Service::call(&mut grpc, axum_req).await {
                    Ok(r) => Ok(r.into_response()),
                    Err(e) => match e {},
                }
            })
        } else {
            let mut http_svc = self.http.clone();
            Box::pin(async move {
                let (parts, body) = req.into_parts();
                let mut axum_req = axum::http::Request::from_parts(parts, Body::new(body));
                axum_req.extensions_mut().insert(PeerAddr(peer));
                match Service::call(&mut http_svc, axum_req).await {
                    Ok(r) => Ok(r),
                    Err(e) => match e {},
                }
            })
        }
    }
}
