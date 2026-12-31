//! 测试支撑：手动推进的「首字截止」信号。
//!
//! 真实计时器配真实调度 = 并行负载下会偶发红。首字预算只有几十毫秒，
//! mock 服务端还得抢到线程把响应写出去；机器一忙，客户端自己就先把预算用完了，
//! 于是断言变成「这台机器当时有多闲」的函数。
//!
//! 这里给测试一个手动信号：「截止到了没」由测试自己说。
//! [`crate::stream`] 里那三处等待在 `#[cfg(test)]` 下会优先听这个信号，
//! 生产构建走的还是 `tokio::time::timeout_at`，行为一个字没改。
//!
//! 用法（假信号是**线程局部**的，所以要用 `current_thread` 运行时）：
//!
//! ```ignore
//! let deadline = crate::test_support::install_deadline_signal();
//! // ……被测代码跑起来……
//! deadline.fire(); // 宣布「首字预算此刻耗尽」
//! ```

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// 一次性信号：触发之后，所有等它的人都醒。
#[derive(Clone, Default)]
pub(crate) struct Signal {
    state: Arc<Mutex<SignalState>>,
}

#[derive(Default)]
struct SignalState {
    fired: bool,
    wakers: Vec<Waker>,
}

impl Signal {
    /// 新建一个还没触发的信号。
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 触发：等着的 future 立刻返回。
    pub(crate) fn fire(&self) {
        let wakers = {
            let mut state = self.state.lock().expect("信号锁坏了");
            state.fired = true;
            std::mem::take(&mut state.wakers)
        };
        for waker in wakers {
            waker.wake();
        }
    }

    /// 是否已经触发。
    pub(crate) fn is_fired(&self) -> bool {
        self.state.lock().expect("信号锁坏了").fired
    }

    /// 等信号触发。
    pub(crate) async fn wait(&self) {
        WaitSignal {
            signal: self.clone(),
        }
        .await
    }
}

/// [`Signal::wait`] 的 future。
struct WaitSignal {
    signal: Signal,
}

impl Future for WaitSignal {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.signal.state.lock().expect("信号锁坏了");
        if state.fired {
            Poll::Ready(())
        } else {
            state.wakers.push(cx.waker().clone());
            Poll::Pending
        }
    }
}

thread_local! {
    /// 当前线程装着的假时钟。没装就是 None → 走真实计时器。
    static DEADLINE_SIGNAL: RefCell<Option<Signal>> = const { RefCell::new(None) };
}

/// 装上假时钟，返回这个信号：测试自己 `fire()` 表示「首字预算耗尽」。
///
/// 线程局部，只影响当前线程；用 `#[tokio::test(flavor = "current_thread")]`。
/// 返回的是守卫：测试结束（哪怕中途 panic）Drop 时自动把线程局部信号卸掉。
/// cargo test 的线程会复用，不卸载的话残留的「已触发」信号会被下一个普通测试
/// 读到，误判成首字超时——这正是并行偶发红的根因。
pub(crate) fn install_deadline_signal() -> DeadlineGuard {
    let signal = Signal::new();
    DEADLINE_SIGNAL.with(|slot| {
        *slot.borrow_mut() = Some(signal.clone());
    });
    DeadlineGuard { signal }
}

/// 假时钟守卫：持有信号，Drop 时卸载当前线程的假时钟。
///
/// 不实现 `Clone`：测试里 `deadline.clone()` 会经 `Deref` 落到 [`Signal::clone`]，
/// 拿到的是普通信号（移进回调也不会提前卸载）；只有守卫本体 Drop 才清线程局部。
pub(crate) struct DeadlineGuard {
    signal: Signal,
}

impl std::ops::Deref for DeadlineGuard {
    type Target = Signal;
    fn deref(&self) -> &Signal {
        &self.signal
    }
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        DEADLINE_SIGNAL.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

/// 当前线程装着的假时钟（没装返回 None）。
pub(crate) fn current_deadline_signal() -> Option<Signal> {
    DEADLINE_SIGNAL.with(|slot| slot.borrow().clone())
}
