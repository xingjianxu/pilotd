# 终端字体

取自 [Maple Mono v7.9](https://github.com/subframe7536/maple-font/releases/tag/v7.9) 的 `MapleMono-NF-CN.zip`（SHA-256 `af913b6322905348b3f50e4397fedc35b3a880db5effcce7969003051dcd3e94`）。将压缩包里的 `LICENSE.txt` 原样放在 [Web 公共目录](../../public/fonts/MapleMono-LICENSE.txt)，随 Hub 内嵌。

在此目录使用 FontTools 4.69.1 和 Brotli 1.2.1 将 Regular 分成两个 WOFF2 文件。两个范围合计保留全部字符，汉字按需下载。更新时同步核对 `terminal.css` 中的范围。

```sh
pyftsubset MapleMono-NF-CN-Regular.ttf --flavor=woff2 --unicodes=U+0000-4DFF,U+A000-10FFFF --name-IDs='*' --output-file=maple-mono-nf-cn-core.woff2
pyftsubset MapleMono-NF-CN-Regular.ttf --flavor=woff2 --unicodes=U+4E00-9FFF --name-IDs='*' --output-file=maple-mono-nf-cn-han.woff2
```
