#!/usr/bin/env python3
# kitty 图像协议人工验收探针（ADR-065）：向被测终端发 ESC _ G 图像序列，逐项
# 展示 RGB/PNG/RGBA 直传、分块续传、分层 z 序、裁剪与多放置、动图、缺省动作、
# 滚动回看、备用屏隔离、删除。画面是否正确只能靠人眼对照每项打印的「预期」；
# 协议层的应答（能力探测、失败应答）由脚本自己从 stdin 读回并打印。
#
# 用法：python3 scripts/kitty-image-probe.py            依次跑全部项
#       python3 scripts/kitty-image-probe.py --list     列出可跑的项
#       python3 scripts/kitty-image-probe.py rgb png -p 只跑指定项，项间等回车
# 退出码：0 = 没读到失败应答；1 = 有失败应答；2 = 用法错误。
#
# 约束：
# - 只在 SSH 会话或 macOS/Linux 本地会话里有图：Windows 本地与 WSL 会话经
#   系统自带 conhost 丢弃 APC，序列到不了终端核心（OpenConsole 会转发，本仓
#   未采用；ADR-065 修订段 3/6），脚本会提示但只有文字。
# - 仅 ghostty 后端显示图像；alacritty 后端不解析 APC，探测无应答。
# - 应答只有 stdin 是终端时读得到（脚本临时把 stdin 切到 raw，读完还原）。
# - 放图后光标在图下方而行高未知：要在图上叠印文字或把光标移到图下方，一律
#   先 DECSC 记位、放图后 DECRC 还原，再按格像素折算——不依赖终端放图后把
#   光标移到哪里。
# - d=A 会删除本会话之前所有的图，「删除」项排在最后。

import argparse
import base64
import os
import platform
import re
import select
import struct
import sys
import time
import zlib

try:
    import termios
except ImportError:  # Windows 没有 termios：读不到应答，按只展示运行
    termios = None

ESC = b"\x1b"
APC_END = ESC + b"\\"
# kitty 规范建议单块不超过 4096 字节，timg/chafa 也按 4096 分块
CHUNK_CHARS = 4096
# 格像素查询（CSI 16t）读不到时的假设：16pt 等宽字体约 20×10。只影响图下方
# 留白与并排图的间距，猜小了文字会贴到图上，猜大了多几行空白
DEFAULT_CELL = (20, 10)
APC_REPLY = re.compile(rb"\x1b_G([^\x1b]*)\x1b\\")
CELL_REPLY = re.compile(rb"\x1b\[(?:6;)?(\d+);(\d+)t")


# ---------- 图像数据（纯标准库） ----------


def quad_pixel(x, y, w, h):
    """四色块：左上红、右上绿、左下蓝、右下黄，四周 3px 白边。"""
    if x < 3 or x >= w - 3 or y < 3 or y >= h - 3:
        return (255, 255, 255)
    if y < h // 2:
        return (255, 0, 0) if x < w // 2 else (0, 200, 0)
    return (0, 0, 255) if x < w // 2 else (255, 255, 0)


def rgb_bytes(w, h, pixel):
    return bytes(component for y in range(h) for x in range(w) for component in pixel(x, y, w, h))


def solid_rgb(w, h, color):
    return bytes(color) * (w * h)


def rgba_bytes(w, h, pixel):
    return bytes(component for y in range(h) for x in range(w) for component in pixel(x, y, w, h))


def gradient_pixel(x, y, w, h):
    return (x * 255 // w, y * 255 // h, (x + y) * 255 // (w + h))


def png_bytes(w, h, pixel):
    """8 位真彩 PNG（颜色类型 2），行滤波器全 0。"""
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w):
            raw.extend(pixel(x, y, w, h))

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    header = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b""))


# ---------- 协议序列 ----------


def transmit(keys, data, chunk_chars=None):
    """一条传输序列；给出 chunk_chars 且载荷超长时按 m=1/m=0 分块续传。"""
    payload = base64.b64encode(data)
    if chunk_chars is None or len(payload) <= chunk_chars:
        return ESC + b"_G" + keys + b";" + payload + APC_END
    parts = [payload[i:i + chunk_chars] for i in range(0, len(payload), chunk_chars)]
    head = ESC + b"_G" + keys + b",m=1;" + parts[0] + APC_END
    body = b"".join(ESC + b"_Gm=1;" + part + APC_END for part in parts[1:-1])
    return head + body + ESC + b"_Gm=0;" + parts[-1] + APC_END


def control(keys):
    """不带数据的动作（放置、删除、探测）。"""
    return ESC + b"_G" + keys + APC_END


def query_keys(keys):
    return b"i=1,a=q,t=d," + keys


# ---------- 探针 ----------


class Probe:
    def __init__(self, reply_timeout, pause):
        self.reply_timeout = reply_timeout
        self.pause = pause
        self.failures = []  # (项, 应答)
        self.can_read = termios is not None and sys.stdin.isatty()
        self.cell = DEFAULT_CELL

    def text(self, message):
        out = message.encode("utf-8")
        sys.stdout.buffer.write(out)
        sys.stdout.buffer.flush()

    def section(self, title):
        self.text(f"\n──────── {title} ────────\n")

    def expect(self, message):
        self.text(f"预期：{message}\n")

    def wait(self, prompt):
        if self.pause:
            input(f"[{prompt}] 回车继续…")
        else:
            time.sleep(2.0)

    def read_raw(self, timeout):
        """读回终端写来的原始字节；stdin 不是终端或平台没有 termios 时为 None。"""
        if not self.can_read:
            return None
        fd = sys.stdin.fileno()
        saved = termios.tcgetattr(fd)
        raw = list(saved)
        # 应答不带回车：关掉规范模式才读得到，关回显免得它被再打印一遍
        raw[3] &= ~(termios.ECHO | termios.ICANON)
        raw[6][termios.VMIN] = 0
        raw[6][termios.VTIME] = 0
        data = b""
        try:
            termios.tcsetattr(fd, termios.TCSANOW, raw)
            deadline = time.monotonic() + timeout
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([fd], [], [], remaining)[0]:
                    break
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                data += chunk
        finally:
            termios.tcsetattr(fd, termios.TCSANOW, saved)
        return data

    def send(self, scene, data):
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
        # 展示类动作带 q=1：成功不应答，失败才应答
        self.note_failures(scene, self.read_raw(self.reply_timeout))

    def note_failures(self, scene, raw):
        for match in APC_REPLY.finditer(raw or b""):
            message = match.group(1).decode("utf-8", "replace")
            self.failures.append((scene, message))
            self.text(f"  ⚠ 终端失败应答：{message}\n")

    def query(self, scene, keys, data):
        sys.stdout.buffer.write(transmit(query_keys(keys), data))
        sys.stdout.buffer.flush()
        return APC_REPLY.findall(self.read_raw(self.reply_timeout) or b"")

    def measure_cell(self):
        """CSI 16t 问格像素；读不到就沿用假设值。"""
        if not self.can_read:
            return
        sys.stdout.buffer.write(ESC + b"[16t")
        sys.stdout.buffer.flush()
        match = CELL_REPLY.search(self.read_raw(self.reply_timeout) or b"")
        if match:
            self.cell = (int(match.group(1)), int(match.group(2)))
            self.text(f"格像素：{self.cell[0]}×{self.cell[1]}\n")

    def rows_of(self, height_px):
        return -(-height_px // self.cell[0])

    def cols_of(self, width_px):
        return -(-width_px // self.cell[1])

    def save_cursor(self):
        sys.stdout.buffer.write(ESC + b"7")
        sys.stdout.buffer.flush()

    def restore_cursor(self):
        sys.stdout.buffer.write(ESC + b"8")
        sys.stdout.buffer.flush()

    def shift_cols(self, columns):
        sys.stdout.buffer.write(b"\x1b[%dC" % columns)
        sys.stdout.buffer.flush()

    def below(self, height_px):
        """光标从图的左上角移到图下方（调用前已 DECRC 回到左上角）。用换行而不是
        CUD 下移：图贴着屏幕底部时 CUD 被下边距截住、后面的文字会压到图上，
        换行则连图一起上卷，与文字的行为一致。"""
        sys.stdout.buffer.write(b"\n" * self.rows_of(height_px) + b"\r")
        sys.stdout.buffer.flush()


# ---------- 各项 ----------


def scene_probe(p):
    p.section("0. 能力探测（a=q）")
    if not p.can_read:
        p.text("stdin 不是终端（或平台没有 termios）：读不到应答，跳过探测。\n")
        return
    # 位图格式的探测查询必须带尺寸（核心对缺 s/v 的查询回 EINVAL: dimensions required），
    # 载荷则要与尺寸等长；PNG 的尺寸取自数据本身
    cases = [
        ("RGB 直传", b"f=24,s=1,v=1", b"\x00\x00\x00", True),
        ("RGBA 直传", b"f=32,s=1,v=1", b"\x00\x00\x00\xff", True),
        ("PNG", b"f=100", png_bytes(1, 1, lambda x, y, w, h: (0, 0, 0)), True),
        ("zlib 压缩 RGB（参考项，不在 ADR-065 范围）", b"f=30,o=z,s=1,v=1", zlib.compress(b"\x00\x00\x00"), False),
    ]
    answered = 0
    for label, keys, data, required in cases:
        replies = p.query("probe", keys, data)
        if not replies:
            p.text(f"  {label}：无应答\n")
            if required:
                p.failures.append(("probe", f"{label} 无应答"))
            continue
        answered += 1
        message = replies[-1].decode("utf-8", "replace")
        p.text(f"  {label}：{message}\n")
        if required and not message.endswith("OK"):
            p.failures.append(("probe", f"{label} {message}"))
    if answered == 0:
        p.text("  全部无应答：当前会话不支持 kitty 图像协议——alacritty 后端，或经系统 conhost 的\n")
        p.text("  Windows 本地/WSL 会话。后面的展示项只会看到文字。\n")


def scene_rgb(p):
    p.section("1. RGB 直传（f=24）")
    p.expect("160×100 四色块：左上红、右上绿、左下蓝、右下黄，四周 3px 白边")
    p.save_cursor()
    p.send("rgb", transmit(b"a=T,f=24,s=160,v=100,i=1,q=1", rgb_bytes(160, 100, quad_pixel)))
    p.restore_cursor()
    p.below(100)


def scene_png(p):
    p.section("2. PNG 直传（f=100，分块续传）")
    p.expect("与上一项相同的四色块（PNG 由终端解码）")
    p.save_cursor()
    # 这张 PNG 很小，按 4096 分不到块：块宽收到 200，走与第 4 项相同的续传路径
    p.send("png", transmit(b"a=T,f=100,i=2,q=1", png_bytes(160, 100, quad_pixel), 200))
    p.restore_cursor()
    p.below(100)


def scene_rgba(p):
    p.section("3. RGBA 与透明（f=32）")
    p.expect("一块蓝色：左半不透明，右半 25% 透明——应明显更浅，透出终端背景色")

    def pixel(x, y, w, h):
        return (0, 60, 220, 255) if x < w // 2 else (0, 60, 220, 64)

    p.save_cursor()
    p.send("rgba", transmit(b"a=T,f=32,s=160,v=100,i=3,q=1", rgba_bytes(160, 100, pixel)))
    p.restore_cursor()
    p.below(100)


def scene_chunk(p):
    p.section("4. 分块续传的大图（f=24，每块 4096 字符）")
    p.expect("320×200 的 RGB 渐变（左黑右红、上黑下绿），整图完整、无错位无撕裂")
    p.save_cursor()
    p.send("chunk", transmit(b"a=T,f=24,s=320,v=200,i=4,q=1", rgb_bytes(320, 200, gradient_pixel), CHUNK_CHARS))
    p.restore_cursor()
    p.below(200)


def scene_layers(p):
    p.section("5. 分层 z 序")
    p.expect("同一行三块 80×60 的灰底，各叠印一行文字：左（z=-1）文字盖在图上、可读；")
    p.expect("中（z=0）与右（z=1）图盖住文字，文字看不见")
    gap = p.cols_of(80) + 2
    labels = ["文字下", "文字上", "文字上"]
    p.save_cursor()
    for index, z in enumerate((-1, 0, 1)):
        if index:
            p.restore_cursor()
            p.shift_cols(gap * index)
        keys = b"a=T,f=24,s=80,v=60,i=%d,z=%d,q=1" % (31 + index, z)
        p.send("layers", transmit(keys, solid_rgb(80, 60, (120, 120, 120))))
    for index, label in enumerate(labels):
        p.restore_cursor()
        p.shift_cols(gap * index + 1)
        p.text(f"  {label} z={[-1, 0, 1][index]}")
    p.restore_cursor()
    p.below(60)


def scene_multi(p):
    p.section("6. 同图多放置与源矩形裁剪")
    p.expect("左边是完整的四色块（p=1）；右边是同一张图的右下象限（p=2，x=80,y=50,w=80,h=50）：")
    p.expect("只有黄块和白边，尺寸 80×50")
    p.save_cursor()
    p.send("multi", transmit(b"a=T,f=24,s=160,v=100,i=40,p=1,q=1", rgb_bytes(160, 100, quad_pixel)))
    p.restore_cursor()
    p.shift_cols(p.cols_of(160) + 2)
    p.send("multi", control(b"a=p,i=40,p=2,x=80,y=50,w=80,h=50,q=1"))
    p.restore_cursor()
    p.below(100)


def scene_anim(p):
    p.section("7. 动图（a=f 追加帧）")
    p.expect("96×96 的红色块（首帧）。后面的绿、蓝两帧不播放：动画后置，只显示首帧，")
    p.expect("不应闪烁（ADR-065）")
    p.save_cursor()
    p.send("anim", transmit(b"a=T,f=24,s=96,v=96,i=10,q=1", solid_rgb(96, 96, (255, 0, 0))))
    p.send("anim", transmit(b"a=f,f=24,s=96,v=96,i=10,r=2,z=500,q=1", solid_rgb(96, 96, (0, 200, 0))))
    p.send("anim", transmit(b"a=f,f=24,s=96,v=96,i=10,r=3,z=500,q=1", solid_rgb(96, 96, (0, 0, 255))))
    p.restore_cursor()
    p.below(96)


def scene_default(p):
    p.section("8. 缺省动作（不带 a）")
    p.expect("下面这一行左边没有图：缺省动作是 t，仅传输不显示（kitty 规格语义）")
    p.send("default", transmit(b"f=24,s=160,v=100,i=11,q=1", rgb_bytes(160, 100, quad_pixel)))
    p.text("← 这一行左边不应有图\n")
    p.expect("紧接着用 a=p 把刚传输的图放出来：现在应出现四色块")
    p.save_cursor()
    p.send("default", control(b"a=p,i=11,q=1"))
    p.restore_cursor()
    p.below(100)


def scene_scroll(p):
    p.section("9. 滚动进历史与回看重绘")
    p.expect("下面放一张图，再输出 40 行把它推出屏幕；向上滚动约 40 行，图应在原位重绘；")
    p.expect("滚回底部后不再显示")
    p.save_cursor()
    p.send("scroll", transmit(b"a=T,f=24,s=160,v=100,i=12,q=1", rgb_bytes(160, 100, quad_pixel)))
    p.restore_cursor()
    p.below(100)
    for number in range(1, 41):
        p.text(f"scroll line {number:02d}（把上面的图推出屏幕）\n")


def scene_altscreen(p):
    p.section("10. 备用屏隔离（1049）")
    p.expect("主屏放一张红块 → 进入备用屏放一张绿块（备用屏里看不到红块）→ 退出后红块原样恢复、")
    p.expect("绿块消失")
    p.save_cursor()
    p.send("altscreen", transmit(b"a=T,f=24,s=80,v=60,i=13,q=1", solid_rgb(80, 60, (220, 40, 40))))
    p.restore_cursor()
    p.below(60)
    p.text("↓ 进入备用屏\n")
    sys.stdout.buffer.write(ESC + b"[?1049h")
    sys.stdout.buffer.flush()
    p.text("【备用屏】下面的绿块属于备用屏；主屏的红块不应出现在这里\n")
    p.save_cursor()
    p.send("altscreen", transmit(b"a=T,f=24,s=80,v=60,i=14,q=1", solid_rgb(80, 60, (40, 180, 60))))
    p.restore_cursor()
    p.below(60)
    p.wait("备用屏画面已就绪")
    sys.stdout.buffer.write(ESC + b"[?1049l")
    sys.stdout.buffer.flush()
    p.text("↑ 已回到主屏：上面的红块应原样恢复，备用屏的绿块不在了\n")


def scene_delete(p):
    p.section("11. 删除命令")
    p.expect("左红右绿两块 → 按 id 删掉红块（d=i,i=21）后只剩绿块 → d=A 删除全部")
    gap = p.cols_of(80) + 2
    p.save_cursor()
    p.send("delete", transmit(b"a=T,f=24,s=80,v=60,i=21,q=1", solid_rgb(80, 60, (220, 40, 40))))
    p.restore_cursor()
    p.shift_cols(gap)
    p.send("delete", transmit(b"a=T,f=24,s=80,v=60,i=22,q=1", solid_rgb(80, 60, (40, 180, 60))))
    p.restore_cursor()
    p.below(60)
    p.wait("两块都在")
    p.send("delete", control(b"a=d,d=i,i=21,q=1"))
    p.wait("红块应已消失")
    p.send("delete", control(b"a=d,d=A,q=1"))
    p.text("↑ 两块都已删除；d=A 会连同本会话之前所有的图一起删——向上滚动，之前各项的图\n")
    p.text("  也应全部消失\n")


SCENES = {
    "probe": ("能力探测", scene_probe),
    "rgb": ("RGB 直传", scene_rgb),
    "png": ("PNG 直传（分块）", scene_png),
    "rgba": ("RGBA 与透明", scene_rgba),
    "chunk": ("分块续传大图", scene_chunk),
    "layers": ("分层 z 序", scene_layers),
    "multi": ("同图多放置与裁剪", scene_multi),
    "anim": ("动图首帧", scene_anim),
    "default": ("缺省动作仅传输", scene_default),
    "scroll": ("滚动进历史与回看", scene_scroll),
    "altscreen": ("备用屏隔离", scene_altscreen),
    "delete": ("删除命令", scene_delete),
}


def warn_if_conpty():
    # 「WSL 会话」指经 wsl.exe 启动的那种（带 WSL_DISTRO_NAME）；SSH 登录进分发版
    # 没有这个变量，而那条路恰恰能出图，不能只看内核名里有没有 microsoft
    if platform.system() == "Windows" or "WSL_DISTRO_NAME" in os.environ:
        sys.stdout.buffer.write(
            "提示：Windows 本地与 WSL 会话经系统 conhost，图像序列到不了终端核心，这里只会有文字。\n"
            "      请在 SSH 会话或 macOS/Linux 本地会话里运行（ADR-065 修订段 3）。\n".encode("utf-8")
        )
        sys.stdout.buffer.flush()


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="kitty 图像协议人工验收探针（ADR-065）。画面按各项「预期」人工对照；"
                    "协议层应答由脚本读回。",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("scenes", nargs="*", metavar="项", help="要跑的项（见 --list）；不带则依次跑全部")
    parser.add_argument("--list", action="store_true", help="列出可跑的项后退出")
    parser.add_argument("-p", "--pause", action="store_true", help="需要停留的项等回车再继续（默认停 2 秒）")
    parser.add_argument("--reply-timeout", type=float, default=0.6, metavar="秒",
                        help="等终端应答的秒数（默认 0.6；网络延迟大可调高）")
    args = parser.parse_args(argv)
    if args.list:
        for name, (title, _) in SCENES.items():
            print(f"{name:<10} {title}")
        return 0
    unknown = [name for name in args.scenes if name not in SCENES]
    if unknown:
        parser.error(f"未知的项：{'、'.join(unknown)}（可用项见 --list）")

    warn_if_conpty()
    probe = Probe(args.reply_timeout, args.pause)
    probe.measure_cell()
    for name in args.scenes or list(SCENES):
        SCENES[name][1](probe)

    probe.section("结论")
    if not probe.can_read:
        probe.text("stdin 不是终端：只做了展示，协议层应答未读取。画面请按各项「预期」人工对照。\n")
        return 0
    if probe.failures:
        probe.text("协议层有失败：\n")
        for scene, message in probe.failures:
            probe.text(f"  [{scene}] {message}\n")
        return 1
    probe.text("协议层：没有失败应答。画面请按各项「预期」人工对照。\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
