//! 一次对话的三段，按依赖方向排：读上下文 → 拼 prompt → 生成与落库。
//!
//! 拆分前这些逻辑都挤在 `routes/chat.rs` 的一个函数里（490 行），
//! 所以这里只做搬运：行为与拆分前逐行等价，只是把「读」「拼」「写」各自的锁和副作用关在各自文件里。

pub mod assembly;
pub mod generate;
pub mod persist;
pub mod view;
