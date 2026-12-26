//! The WebRTC handshake and the read-only planning handshake share only
//! their lifetime. Microphone and playback controls belong to the media peer.
use crate::voice::Mode;
use anyhow::{Result, anyhow};
use std::future::Future;
use tokio::sync::watch;

/// Keep the SDP answer on a planner error so the caller can close exactly
/// that call. A failed dial cancels planning without awaiting its network
/// acknowledgement. No microphone or desktop input is permitted here.
pub(super) async fn connect<T, P>(
    mut media: watch::Receiver<Mode>,
    dial: impl Future<Output = Result<T>>,
    prepare: impl FnOnce(watch::Receiver<Mode>) -> P,
) -> Result<(T, Result<()>)>
where
    P: Future<Output = Result<()>> + Send + 'static,
{
    let (stop, control) = watch::channel(Mode::Listen);
    let planner = tokio::spawn(prepare(control));
    let ending = async move {
        let _ = media
            .wait_for(|v| matches!(v, Mode::Stop | Mode::Hangup))
            .await;
    };
    tokio::pin!(dial, ending);
    let stopped = || {
        stop.send_replace(Mode::Stop);
        Err(anyhow!("拨号已取消"))
    };
    let answer = tokio::select! {
        biased;
        _ = &mut ending => {
            let cancelled = stopped();
            return Ok((dial.await?, cancelled));
        }
        answer = &mut dial => match answer {
            Ok(value) => value,
            Err(error) => {
                stop.send_replace(Mode::Stop);
                return Err(error);
            }
        },
    };
    let ready = tokio::select! {
        biased;
        _ = &mut ending => stopped(),
        result = planner => result.unwrap_or_else(|_| Err(anyhow!("规划初始化已中断"))),
    };
    Ok((answer, ready))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::{sync::oneshot, time::timeout};

    #[tokio::test]
    async fn a_failed_dial_cancels_the_setup_without_waiting_for_its_receipt() {
        let (_tx, rx) = watch::channel(Mode::Listen);
        let (cancelled, seen) = oneshot::channel();
        let task = connect(
            rx,
            async { Err::<(), _>(anyhow!("no transport")) },
            move |mut stop| async move {
                let _ = stop.changed().await;
                cancelled.send(*stop.borrow()).unwrap();
                std::future::pending().await
            },
        );
        let err = timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.to_string(), "no transport");
        assert_eq!(
            timeout(Duration::from_secs(2), seen)
                .await
                .unwrap()
                .unwrap(),
            Mode::Stop
        );
    }

    #[tokio::test]
    async fn mute_and_playback_controls_do_not_cancel_or_consume_the_media_state() {
        let (voice, mut controls) = crate::voice::Voice::channel(false);
        let dial = async {
            for mode in [Mode::Listen, Mode::Mute, Mode::Interrupt, Mode::Quiet] {
                voice.signal(mode);
                tokio::task::yield_now().await;
            }
            Ok(42)
        };
        let (answer, role) = connect(controls.mode.clone(), dial, |stop| async move {
            assert!(!stop.has_changed().unwrap());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(answer, 42);
        role.unwrap();
        assert!(controls.mode.has_changed().unwrap());
        assert_eq!(controls.initial_mute(), Some(true));
        assert_eq!(
            timeout(Duration::from_secs(1), controls.next())
                .await
                .unwrap(),
            Mode::Interrupt
        );
        assert!(!controls.allows_input());
    }

    #[tokio::test]
    async fn hangup_or_planning_failure_retains_the_call_for_cleanup() {
        for mode in [Mode::Hangup, Mode::Stop] {
            let (_tx, rx) = watch::channel(mode);
            let (answer, role) = connect(rx, async { Ok(42) }, |_| std::future::pending())
                .await
                .unwrap();
            assert_eq!(answer, 42);
            assert!(role.is_err());
        }
        let (_tx, rx) = watch::channel(Mode::Listen);
        let (answer, role) = connect(rx, async { Ok(42) }, |_| async { Err(anyhow!("declined")) })
            .await
            .unwrap();
        assert_eq!(answer, 42);
        assert_eq!(role.unwrap_err().to_string(), "declined");
    }
}
