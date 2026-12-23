use crate::harness::{SECOND, Server, User, World, within};

async fn status(server: &Server, path: &str) -> (u16, String) {
    let mut user = User::stranger();
    let answer = tokio::time::timeout(5 * SECOND, user.get(server, path));
    let answer = answer.await.expect("a health check answers quickly");
    (answer.status.as_u16(), answer.body)
}

#[tokio::test(flavor = "multi_thread")]
async fn r30_readiness_follows_postgres_and_redis() {
    let world = World::new().await;
    let server = world.start().await;
    assert_eq!(status(&server, "/healthz").await.0, 200);
    assert_eq!(status(&server, "/readyz").await.0, 200);

    for (name, service) in [("Postgres", &server.postgres), ("Redis", &server.redis)] {
        service.cut();
        within(10 * SECOND, "not ready", async || {
            status(&server, "/readyz").await.0 == 503
        })
        .await;
        let (_, body) = status(&server, "/readyz").await;
        for detail in ["127.0.0.1", "localhost", "postgres:", "password", "test_"] {
            assert!(!body.contains(detail), "{name}: {body}");
        }
        // Restarting the process would not help, so it still counts as healthy.
        assert_eq!(status(&server, "/healthz").await.0, 200, "{name}");
        service.restore();
        within(10 * SECOND, "ready again", async || {
            status(&server, "/readyz").await.0 == 200
        })
        .await;
    }
}
