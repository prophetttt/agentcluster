//! 隔离凭证服务 Unix Socket 客户端适配器。仅传递授权引用，绝不回传响应体。

use crate::{
    application::leases::{BrokerFailure, CredentialBroker},
    concept::lease::{CredentialAction, LeaseIdentity},
};
use futures_util::future::BoxFuture;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
pub struct UnixCredentialBroker;

impl UnixCredentialBroker {
    fn socket_path() -> Option<PathBuf> {
        std::env::var_os("AGENTCLUSTER_CREDENTIAL_BROKER_SOCKET")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BrokerWireRequest<'a> {
    version: u8,
    node_id: &'a str,
    run_id: &'a str,
    #[serde(flatten)]
    identity: LeaseIdentity,
    request: CredentialAction,
}

impl CredentialBroker for UnixCredentialBroker {
    fn is_configured(&self) -> bool {
        Self::socket_path().is_some()
    }

    fn authorize<'a>(
        &'a self,
        node_id: &'a str,
        run_id: &'a str,
        identity: LeaseIdentity,
        action: CredentialAction,
    ) -> BoxFuture<'a, Result<(), BrokerFailure>> {
        Box::pin(async move {
            let path = Self::socket_path().ok_or(BrokerFailure::Unknown)?;
            let payload = BrokerWireRequest {
                version: 1,
                node_id,
                run_id,
                identity,
                request: action,
            };
            broker_request(&path, &payload).await
        })
    }
}

async fn broker_request(path: &Path, payload: &impl Serialize) -> Result<(), BrokerFailure> {
    let payload = serde_json::to_vec(payload).map_err(|_| BrokerFailure::Unknown)?;
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = tokio::net::UnixStream::connect(path).await?;
        stream.write_all(&payload).await?;
        stream.shutdown().await?;
        let mut ack = Vec::new();
        stream.take(4).read_to_end(&mut ack).await?;
        Ok::<_, std::io::Error>(ack)
    })
    .await;
    match result {
        Ok(Ok(bytes)) if bytes == b"OK\n" => Ok(()),
        Ok(Ok(_)) => Err(BrokerFailure::Denied),
        _ => Err(BrokerFailure::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    #[ignore = "requires local socket"]
    async fn broker_never_forwards_an_unexpected_secret() {
        let node = crate::support::SocketDir::create();
        let path = node.0.join("test.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let peer = tokio::spawn(async move {
            for reply in ["OK\n", "OK\nprivate-cookie"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut data = String::new();
                stream.read_to_string(&mut data).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&data).unwrap()["grantId"],
                    "grant_ref"
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let msg = json!({"grantId":"grant_ref"});
        broker_request(&path, &msg).await.unwrap();
        let err = broker_request(&path, &msg).await.unwrap_err();
        assert_eq!(err, BrokerFailure::Denied);
        peer.await.unwrap();
    }
}
