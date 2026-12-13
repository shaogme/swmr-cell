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
    .auto_reclaim_threshold(Some(128)) // 退休队列长度超过 128 时触发（默认：16）
    .max_reclaim_interval(16.try_into().unwrap()) // 最迟再写 16 次就重试
    .auto_reclaim_batch(32.try_into().unwrap())   // 每次写入至多析构 32 个值
    .build(0);
```

- 队列长度必须**超过**阈值。自动扫描成功却没有可回收值时，隔 2、4、8……次新发布再试，间隔默认最多 64 次。将 `max_reclaim_interval` 设为 1 可恢复 0.4.0 超过阈值后每写必扫的行为。屏障错误不算无进展；手动 `try_collect()` 总是立即尝试扫描。
- `auto_reclaim_batch` 限制单次写入自动析构的对象数，默认不限。后续写入可继续处理已确认安全的前缀，不必重复执行屏障。预算为 1 时，每写一次又退休一个值，无法减小积压。此预算不限制手动回收、退出清理或单个用户析构函数的耗时。
- `garbage_count()` 返回积压量；`reclaim_stats()` 返回成功扫描次数、已回收数量和连续无进展次数。长期守卫仍能让队列持续增长。减少扫描次数不等于限制内存。

### 区分发布前拒绝与发布后错误

`try_update(FnOnce(&T) -> T)` 只调用一次闭包，`try` 不表示业务闭包可返回错误。闭包 panic 时尚未发布；自动回收返回 `BarrierError` 时**已经发布**，只能重试 `try_collect()`。用户析构函数也可能在发布后 panic，打断回收。

初始版本为 0，空闲槽保留 `usize::MAX`。达到 `usize::MAX - 1` 后继续直接写入，会在发布、执行更新闭包前 panic；32 位环境尤其需要考虑。可先申请一次性写入许可，在拒绝时保留输入：

```rust
use swmr_cell::{SwmrCell, WriteRejection};

let mut cell = SwmrCell::new(String::new());
let input = String::from("next");
match cell.try_reserve_write(256) {
    Err(WriteRejection::VersionExhausted) => { /* 仍持有 input，换新 cell */ }
    Err(WriteRejection::BacklogFull) => { /* 仍持有 input，等读者释放后再回收 */ }
    Ok(permit) => permit.try_store(input).unwrap(), // Portable
}
```

许可独占借用写者，检查版本和积压量，不预留分配器内存。若要限制积压，必须**每次写入都申请许可**。限制单位为对象数而非字节；最近两次退休值会保留，持续写入至少要留出三个位置。传 `usize::MAX` 可只检查版本。丢弃未使用的许可不会改变状态。

## 快照与回收

1. 守卫固定对象身份，不禁止载荷的内部可变性。`guard.version()` 是**保护下界**，不是精确的快照编号。版本和指针分别读取；重入 `pin()` 可取得更新指针，但沿用外层的保护版本，`guard.clone()` 则复制原指针。需要精确配对时，把业务编号放在不可变载荷内。重入计数耗尽会在改变状态前 panic。
2. 单写者先发布指针，再发布版本。读者先登记版本，再执行轻屏障、校验回收界线并获取指针。写者成功执行配对重屏障后才扫描；只回收严格早于最小活跃版本和当前版本饱和减二的安全前缀。扫描后发布的界线不能替代配对屏障。
3. `LocalReader` 是 `!Sync`，不是线程绑定；当 `T: Send + Sync` 时，未被借用的读者可以移交给另一线程。建议每个工作线程复用一个读者。工厂克隆只复制句柄，读者克隆则注册新槽。注册表达到 64 个槽后，每次注册检查至多四个旧槽；回收扫描也会清理失效槽。空闲时没有后台清理线程。
4. 关停时先停止注册，等待守卫释放，写者显式回收，再释放写者、工厂和读者。若写者先退出，剩余值的析构由最后一个共享句柄承担。即使只剩空闲工厂，退休队列也会保留。

详见[回收性能对照及取舍](docs/reclamation.md)。

## 测试

- 原生：`cargo test --locked`。在支持加速的平台设置 `SWMR_REQUIRE_ACCELERATED=1` 强制验证加速路径。`--features loom` 单独启用及 `--all-features` 仍使用原生实现。
- 模型：`RUSTFLAGS="--cfg swmr_loom" LOOM_MAX_PERMUTATIONS=20000 cargo test --locked --release --features loom --test loom_tests`。用 `RUSTFLAGS` 把 `--cfg swmr_loom` 传给整个 Rust 依赖图，而不只是当前 crate。仍须启用本 crate 的 `--features loom`，仅传 cfg 会报错。运行模型文档测试时再设 `RUSTDOCFLAGS="--cfg swmr_loom"`。

## 许可证

本项目采用以下任一许可证授权：

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

由你选择。
