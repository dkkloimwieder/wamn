use super::*;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use tokio::net::TcpListener;

#[path = "../../tests/support/pty.rs"]
mod pty;

fn serial(path: PathBuf) -> Device {
    Device::serial(SerialConfig {
        path,
        baud: 9600,
        max_frame: 256,
    })
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(3)
}

#[tokio::test]
async fn blocked_serial_write_times_out_and_closes_without_sending_the_rest() {
    let (controller, path) = pty::pseudo_terminal();
    rustix::fs::fcntl_setfl(&controller, rustix::fs::OFlags::NONBLOCK).unwrap();
    let writes = crate::writes::Writes::default();
    let device = serial(path);
    let data = vec![1; MAX_BODY_BYTES];
    let controller = register(controller).unwrap();
    let end = deadline();
    let (result, ()) = tokio::join!(device.exchange(&writes, &data, false, end), async {
        let _ready = timeout_at(end, controller.readable())
            .await
            .unwrap()
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(end.saturating_duration_since(Instant::now())).await;
    });
    let failure = result.unwrap_err();
    assert!(Instant::now() >= end);
    assert!(matches!(failure.error, DeviceError::Timeout));
    // Bytes already delivered to the controller survive the flush. EIO marks
    // the closed tty after those bytes, with no writer left to resume.
    let mut received = Vec::new();
    let error = controller.get_ref().read_to_end(&mut received).unwrap_err();
    assert_eq!(
        error.raw_os_error(),
        Some(rustix::io::Errno::IO.raw_os_error())
    );
    assert!(!received.is_empty() && received.len() < data.len());
}

#[tokio::test]
async fn serial_reopens_the_path_after_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("port");
    let (controller, path) = pty::pseudo_terminal();
    symlink(path, &link).unwrap();
    let writes = crate::writes::Writes::default();
    let device = serial(link.clone());
    device
        .exchange(&writes, b"a", false, deadline())
        .await
        .unwrap();
    drop(controller);
    let (next, path) = pty::pseudo_terminal();
    rustix::fs::fcntl_setfl(&next, rustix::fs::OFlags::NONBLOCK).unwrap();
    let next = register(next).unwrap();
    std::fs::remove_file(&link).unwrap();
    symlink(path, &link).unwrap();
    let error = device
        .exchange(&writes, b"b", false, deadline())
        .await
        .unwrap_err();
    assert!(matches!(error.error, DeviceError::Transport(_)));
    device
        .exchange(&writes, b"c", false, deadline())
        .await
        .unwrap();
    let mut received = [0];
    timeout_at(
        deadline(),
        next.async_io(Interest::READABLE, |mut file| {
            file.read_exact(&mut received)
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(&received, b"c");
}

#[tokio::test]
async fn waiting_for_the_serial_port_counts_against_the_deadline() {
    let (controller, path) = pty::pseudo_terminal();
    rustix::fs::fcntl_setfl(&controller, rustix::fs::OFlags::NONBLOCK).unwrap();
    let controller = register(controller).unwrap();
    let writes = crate::writes::Writes::default();
    let device = serial(path);
    let end = deadline();
    let (answer, ()) = tokio::join!(biased;
        device.exchange(&writes,b"a", true, end),
        async {
            let mut first = [0];
            timeout_at(end, controller.async_io(Interest::READABLE, |mut file| file.read_exact(&mut first))).await.unwrap().unwrap();
            assert_eq!(&first, b"a");
            tokio::time::pause();
            let wait = Instant::now() + Duration::from_millis(100);
            let failure = device.exchange(&writes,b"b", false, wait).await.unwrap_err();
            assert!(matches!(failure.error, DeviceError::Timeout));
            assert!(Instant::now() >= wait);
            assert_eq!(controller.get_ref().read(&mut first).unwrap_err().kind(), io::ErrorKind::WouldBlock);
            tokio::time::resume();
            controller.get_ref().write_all(b"ok\n").unwrap();
        }
    );
    assert_eq!(answer.unwrap(), b"ok");
}

#[tokio::test]
async fn printer_status_before_reading_does_not_truncate_a_tcp_write() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let writes = crate::writes::Writes::default();
    let device = Device::Tcp(TcpConfig {
        address: listener.local_addr().unwrap().to_string(),
        max_frame: 4096,
    });
    let data = vec![42; MAX_BODY_BYTES];
    let end = deadline();
    let send = device.exchange(&writes, &data, false, end);
    tokio::pin!(send);
    let mut peer = tokio::select! {
        biased;
        result = &mut send => panic!("closed before the final printer status: {result:?}"),
        peer = async {
            let (mut peer, _) = listener.accept().await.unwrap();
            peer.write_all(b"ready\n").await.unwrap();
            let mut received = Vec::new();
            peer.read_to_end(&mut received).await.unwrap();
            assert!(received == data);
            peer
        } => peer,
    };
    peer.write_all(b"done\n").await.unwrap();
    peer.shutdown().await.unwrap();
    send.await.unwrap();
}
