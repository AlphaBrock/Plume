---
title: 公众号样稿
tags: [plume, wechat]
---

# Plume 复制到公众号样稿

[TOC]

这篇样稿把 Plume 支持的内容都用了一遍，用来检查粘贴到公众号后样式是否还在。This paragraph mixes 中文 and English，包含 **加粗**、*斜体*、***粗斜体***、~~删除线~~、==高亮==、`inline code`、x^2^ 和表情 🚀😀。

第二段比较长，用来看行距、两端的边距和换行：写作工具应该安静地待在一边，让人把注意力放在文字上。A long English sentence is here to check that words wrap at word boundaries instead of being cut in the middle.

## 一、标题与 `代码` 和**重点**

### 三级标题：中英 Mixed Heading

#### 四级标题

##### 五级标题

###### 六级标题

## 二、列表

- 第一项，文字故意写得很长，长到在手机上一定会换行，用来看第二行是不是和第一行的文字对齐
- 第二项带子列表
  - 二级 **加粗**
    - 三级 `code`
  - 二级第二项
- 第三项有两段

  这是第三项的第二段。

1. 有序第一项
2. 有序第二项
   1. 子项一
   2. 子项二
3. 带代码的一项

   ```bash
   cargo build --release
   ```

- [x] 已经完成的任务
- [ ] 还没有完成的任务

## 三、引用与提示

> 引用一段话，里面有 **加粗** 和 [链接](https://github.com/doocs/md)。
>
> 引用的第二段。
>
> > 嵌套的引用

> [!NOTE]
> 一般信息。

> [!TIP]
> 第一段。
>
> - 提示块里的列表
> - 第二项

> [!IMPORTANT]
> 重要内容。

> [!WARNING]
> 需要注意。

> [!CAUTION]
> 可能出错的操作。

## 四、代码

```rust
/// 注释里有中文
fn main() {
    let names = ["Plume", "公众号"];
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            println!("{i}: {name} 这一行很长，用来看代码块能不能左右滚动，而不是被硬折成两行或者撑破页面");
        }
    }
}
```

```python
def fib(n: int) -> int:
	# 用制表符缩进
	return n if n < 2 else fib(n - 1) + fib(n - 2)
```

## 五、表格

| 左对齐 | 居中 | 右对齐 |
|:-----|:---:|-----:|
| 苹果 | 🍎 | 12 |
| 香蕉 **熟** | `code` | 3.5 |

| 功能 | 桌面端 | 手机端 | 网页端 | 说明 | 负责人 | 预计时间 |
|---|---|---|---|---|---|---|
| 所见即所得编辑 | 支持 | 计划中 | 不支持 | 这一列文字比较多，会在十几个字以后换行 | 张三 | 2026 年第一季度 |
| 复制到公众号 | 支持 | 不支持 | 不支持 | 只复制，不登录账号 | 李四 | 2026 年第二季度 |

## 六、公式

行内公式 $E = mc^2$ 和 $\sum_{i=1}^{n} i = \frac{n(n+1)}{2}$ 应该和文字对齐。

$$
\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}
$$

$$
f(x) = a_0 + a_1 x + a_2 x^2 + a_3 x^3 + a_4 x^4 + a_5 x^5 + a_6 x^6 + a_7 x^7 + a_8 x^8 + a_9 x^9 + a_{10} x^{10}
$$

## 七、图表

```mermaid
graph LR
    A[写 Markdown] --> B{要发公众号?}
    B -->|是| C[复制]
    B -->|否| D[保存]
```

```mermaid
sequenceDiagram
    participant 作者
    participant Plume
    participant 公众号
    作者->>Plume: 点「复制到微信公众号」
    Plume-->>作者: 已复制
    作者->>公众号: Ctrl+V
```

## 八、图片与链接

![带说明的内嵌图片](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAADAAAAAYCAIAAAAzn+mLAAAAKklEQVR42u3OAQkAAAgDsKc1raFeQ3CwAEtmbxESEhISEhISEhISEvoVKufbYUz3QteWAAAAAElFTkSuQmCC)

外部链接 [Plume 的灵感来源](https://github.com/doocs/md)，同一个网址[再来一次](https://github.com/doocs/md)；网址本身 <https://example.com/docs>；公众号文章 [可以点](https://mp.weixin.qq.com/s/example)；文内跳转 [回到列表](#二列表)。脚注[^1]和另一个脚注[^note]。

[^1]: 第一条脚注，里面有 [链接](https://example.com/note)。
[^note]: 第二条脚注，**带加粗**。

---

## 九、HTML 与其他

<div align="center"><b>居中的 HTML</b><br><font color="#c0392b">红色文字</font> <kbd>Ctrl</kbd> + <kbd>V</kbd></div>

<details>
<summary>折叠块的标题</summary>

折叠块里的内容，公众号里会直接展开。

</details>

<video src="demo.mp4" controls></video>

最后一段，用来看末尾的样式有没有丢。
