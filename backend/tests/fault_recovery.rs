use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[tokio::test]
async fn child_process_holds_uncommitted_transaction_until_killed() {
    let Ok(raw_path) = std::env::var("CRAI_FAULT_TEST_DB") else {
        return;
    };
    let db_path = PathBuf::from(raw_path);
    let marker = db_path.with_extension("ready");
    let options = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("child should open the isolated test database");
    let mut tx = pool.begin().await.expect("child should begin transaction");
    sqlx::query("INSERT INTO crash_fixture(value) VALUES('uncommitted')")
        .execute(&mut *tx)
        .await
        .expect("child should write uncommitted state");
    fs::write(&marker, "transaction-open")
        .expect("child should signal that its transaction is open");
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}

#[tokio::test]
async fn killing_worker_process_rolls_back_uncommitted_sqlite_state() {
    let root = std::env::temp_dir().join(format!("crai-fault-recovery-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).expect("create isolated fault-test directory");
    let db_path = root.join("fault.db");
    let marker = db_path.with_extension("ready");

    let options = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open isolated fault-test database");
    sqlx::query("CREATE TABLE crash_fixture(value TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("create fixture table");
    pool.close().await;

    let executable = std::env::current_exe().expect("resolve integration test executable");
    let mut child = Command::new(executable)
        .args([
            "--exact",
            "child_process_holds_uncommitted_transaction_until_killed",
            "--nocapture",
        ])
        .env("CRAI_FAULT_TEST_DB", &db_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn isolated crash-fixture process");

    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.exists() && Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("poll child process") {
            panic!("child exited before opening its transaction: {status}");
        }
        thread::sleep(Duration::from_millis(25));
    }
    if !marker.exists() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("child did not reach the uncommitted transaction");
    }

    child
        .kill()
        .expect("terminate child while transaction is uncommitted");
    let _ = child.wait();

    let options = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("reopen database after abrupt worker termination");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM crash_fixture")
        .fetch_one(&pool)
        .await
        .expect("read recovered database");
    assert_eq!(
        rows, 0,
        "uncommitted worker state must not survive process death"
    );
    pool.close().await;

    let _ = fs::remove_dir_all(&root);
}
