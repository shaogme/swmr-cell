# SWMR-Cell: 基于版本的单写多读单元

[![Crates.io](https://img.shields.io/crates/v/swmr-cell)](https://crates.io/crates/swmr-cell)
[![Documentation](https://docs.rs/swmr-cell/badge.svg)](https://docs.rs/swmr-cell)
[![License](https://img.shields.io/crates/l/swmr-cell)](LICENSE-MIT)

[English Documentation](./README.md)

为单写者、多读者提供基于版本的单元。读者注册后，`pin()` 路径不加锁，但在并发写入和回收时可能重试；读者注册和写侧回收可能加锁。

读守卫存活期间可以借用快照。写者先退休旧值，等所有活跃读者都不再能看到它们时再回收。读者或读者工厂可晚于写者销毁，此时剩余退休值等最后一个共享句柄销毁后释放。

## 使用方法

在 `Cargo.toml` 中添加 `swmr-cell`：

```toml
[dependencies]
swmr-cell = "0.4"
```

### 选择屏障后端

`SwmrCell<T, B = Portable>` 的写者、读者工厂、读者和读守卫使用同一个具体后端类型。默认的 `SwmrCell::new(value)` 使用 `Portable`，不依赖系统探测，保留无返回错误的 `store`、`update` 和 `collect` 方法。

读密集场景可先探测系统支持，再构造加速版：

```rust
use swmr_cell::{Accelerated, BarrierError, SwmrCell};

fn run() -> Result<(), BarrierError> {
    let backend = Accelerated::try_init()?;
    let mut cell = SwmrCell::builder()
        .with_backend(backend)
        .auto_reclaim_threshold(Some(128))
        .build(42);
    let reader = cell.local_reader();
    assert_eq!(*reader.pin(), 42);

    cell.try_store(43)?;
    cell.try_collect()?;
    Ok(())
}
```

默认配置也可通过 `SwmrCell::try_new_accelerated(value)` 构造。若需要自动回退且保留原始输入，先匹配 `Accelerated::try_init()` 的结果：成功时把已验证后端交给泛型启动函数，失败时传 `Portable`。把具体类型留在常驻线程或批处理内部，`pin()` 就不需要分派；如果在非泛型枚举外壳上单次查询，分派成本仍在。

**写侧错误：** 若重屏障失败，`try_collect()` 不会推进回收阈值，也不释放退休值。若 `try_store()` 或 `try_update()` 的自动回收失败，写入已经生效，应重试回收而不是重复写入。读者存活期间不要切换后端。

**从 0.3 迁移：** `SwmrCell<T, false>` 改为 `SwmrCell<T>` 或 `SwmrCell<T, Portable>`；`SwmrCell<T, true>` 和 `.read_preferred()` 改用显式初始化的 `Accelerated`。读者、工厂和守卫的类型参数也同样替换。`Default` 和 `From<T>` 只构造便携版。

### no_std 支持

要在 `no_std` 环境中使用 `swmr-cell`，请禁用默认特性并启用 `spin` 特性. 注意：本库依赖 `alloc`，因此需要提供全局分配器。

```toml
[dependencies]
swmr-cell = { version = "0.4", default-features = false, features = ["spin"] }
```

### 基本示例

```rust
use swmr_cell::SwmrCell;

// 1. 使用初始值创建一个新的 SWMR 单元
let mut cell = SwmrCell::new(42i32);

// 2. 为当前线程创建一个本地读取者（每个线程都需要自己的 local reader）
let local = cell.local_reader();

// 3. Pin 住并读取值
// guard 提供了 pin 时刻的值的快照
let guard = local.pin();
assert_eq!(*guard, 42);
drop(guard); // 读取者不再访问数据

// 4. 写入者更新值
// 这会创建一个新版本；旧版本被标记为退休
cell.store(100i32);

// 5. 读取新值
let guard = local.pin();
assert_eq!(*guard, 100);
```

### 多线程示例

```rust
use swmr_cell::SwmrCell;
use std::thread;

fn main() {
    let mut cell = SwmrCell::new(0);
    
    let mut reader_handles = vec![];
    
    for i in 0..3 {
        // 为每个线程创建一个 LocalReader
        let local = cell.local_reader();
        
        let handle = thread::spawn(move || {
            loop {
                let guard = local.pin();
                let val = *guard;
                println!("Reader {} saw: {}", i, val);
                if val == 10 { break; }
                drop(guard); // 在休眠或执行其他工作前 unpin
                thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        reader_handles.push(handle);
    }
    
    // 写入者更新值
    for i in 1..=10 {
        cell.store(i);
        thread::sleep(std::time::Duration::from_millis(20));
    }
    
    for h in reader_handles {
        h.join().unwrap();
    }
}
```

### 使用 `SwmrReaderFactory` 共享读取者创建能力

如果需要将创建读取者的能力分发给多个线程（例如，在线程动态变化的线程池中），可以使用 `SwmrReaderFactory`。`SwmrReaderFactory` 可克隆；与 `LocalReader` 不同，它在 `T: Send + Sync` 时可以跨线程共享。

```rust
use swmr_cell::SwmrCell;
use std::thread;

let mut cell = SwmrCell::new(0);

// 创建一个可以共享的 SwmrReaderFactory 工厂
let reader_factory = cell.reader_factory();

for i in 0..3 {
    // 为每个线程克隆工厂
    let factory = reader_factory.clone();
    
    thread::spawn(move || {
        // 使用工厂在线程上创建 LocalReader
        let local = factory.local_reader();
        
        // ... 使用 local reader ...
    });
}
```

你也可以从现有的 `LocalReader` 获取 `SwmrReaderFactory`，以便将创建能力传递给另一个线程：

```rust
// 1. Share: 从 LocalReader 创建 SwmrReaderFactory
let local_reader = cell.local_reader();
let factory = local_reader.reader_factory(); 
thread::spawn(move || {
    let local = factory.local_reader();
    // ...
});

// 2. Convert: 消耗 LocalReader 以获取 SwmrReaderFactory
let local_reader = cell.local_reader();
let factory = local_reader.into_swmr(); // 消耗 local_reader
thread::spawn(move || {
    let local = factory.local_reader();
    // ...
});
```

### 写入者工具方法

`SwmrCell` 为写入者提供了几种便捷工具：

```rust
let mut cell = SwmrCell::new(10);

// 使用闭包更新值
cell.update(|v| v + 5);
assert_eq!(*cell.get(), 15);

// 访问上一个（已退休）的值
// 适用于回滚或比较
assert_eq!(cell.previous(), Some(&10));
```

## 配置

你可以使用 `SwmrCell::builder()` 自定义垃圾回收行为：

```rust
use swmr_cell::SwmrCell;

let mut cell = SwmrCell::builder()
    .auto_reclaim_threshold(Some(128)) // 在 128 次存储后自动触发 GC（默认：16）
    .build(0);
```

- **auto_reclaim_threshold**：控制在扫描读取者进行回收之前缓冲多少个已退休对象。较大的值会减少 GC 开销，但会增加内存使用。

## 工作原理

1.  **版本**：Cell 维护一个全局单调版本计数器。每次 `store` 都会增加版本。
2.  **读取者**：每个 `LocalReader` 都有一个槽，用于发布它当前正在访问的版本（`active_version`）。
3.  **回收**：当写入者更新值时，旧值连同其所属的版本号一起被加入垃圾队列。
4.  **收集**：写入者扫描所有活跃的读取者槽。它计算当前对任何读取者可见的最小版本。任何严格早于此最小版本的垃圾都可以安全回收。

## 安全性

- `LocalReader` 是 `!Sync` 的，必须保留在使用它的线程上。
- `PinGuard` 的生命周期绑定到 `LocalReader`，并防止底层数据在持有时被释放。
- 通过 `PinGuard` 访问数据是安全的，因为写入者保证不会释放任何对活跃读取者可见的版本。

## 测试

使用 `cargo test --locked` 运行原生测试；使用 `LOOM_MAX_PERMUTATIONS=20000 cargo test --locked --release --features loom --test loom_tests` 运行与 CI 相同的有界模型测试。Loom 只模拟便携后端的栅栏。在支持加速的系统上可设置 `SWMR_REQUIRE_ACCELERATED=1`，让探测失败直接导致原生测试失败，而不是跳过加速用例。

## 许可证

本项目采用以下任一许可证授权：

 * Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
 * MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

由你选择。
