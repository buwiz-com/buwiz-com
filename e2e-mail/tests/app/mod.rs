//! The app signed in to this server: its real client over HTTP.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use bir_submit::secrets::MemoryStore;
use bir_submit::{ClientError, SubmitConfig, Submitter, TokenSource};
use uuid::Uuid;

/// The app's one sign-in, as the client asks its host for it.
struct SignedIn {
    account: Uuid,
    token: String,
}

impl TokenSource for SignedIn {
    fn access_token(
        &self,
        _force_refresh: bool,
    ) -> Pin<Box<dyn Future<Output = Result<String, ClientError>> + Send + '_>> {
        Box::pin(async { Ok(self.token.clone()) })
    }

    fn login(&self) -> Option<String> {
        Some(self.account.to_string())
    }

    fn session_ended(&self) {}
}

/// One device of `account`.
pub fn app(url: &str, account: Uuid, token: String) -> Submitter {
    let config = SubmitConfig::new(url).expect("http to this machine");
    Submitter::new(config, Box::new(MemoryStore::default()), Arc::new(SignedIn { account, token }))
}

/// Serves `router` on this machine: its address.
pub async fn listen(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}
