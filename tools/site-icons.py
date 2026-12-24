"""Draws the website's isometric icons into site/icons. Run from the repository root: python tools/site-icons.py"""
import math, pathlib

OUT = pathlib.Path(__file__).resolve().parent.parent / 'site' / 'icons'
C = math.sqrt(3) / 2
BLUE, CYAN, VIOLET, PINK, ORANGE, YELLOW = '#3b82f6', '#22c7ee', '#8b5cf6', '#ec4899', '#fb8a3c', '#fbbf24'
GREEN, RED, SLATE, STEEL, WHITE, DARK = '#2fcf95', '#f4495d', '#3a475e', '#93a4c0', '#dfe8fb', '#1d2739'


def mix(a, b, t):
    pair = [(int(a[i:i + 2], 16), int(b[i:i + 2], 16)) for i in (1, 3, 5)]
    return '#' + ''.join(f'{round(x + (y - x) * t):02x}' for x, y in pair)


def lit(col, normal):
    x, y, z = (max(0, n) ** 2 for n in normal)
    up, right = z / (x + y + z), x / (x + y + z)
    return mix(mix(col, '#ffffff', .3 * up), '#0b1020', .32 * right)


def n(v):
    return f'{v:.1f}'.rstrip('0').rstrip('.').replace('-0', '0') if abs(v) < .05 else f'{v:.1f}'.rstrip('0').rstrip('.')


def rrect(x, y, w, h, r, steps=5):
    pts = []
    for cx, cy, a in ((x + w - r, y + r, -90), (x + w - r, y + h - r, 0), (x + r, y + h - r, 90), (x + r, y + r, 180)):
        for i in range(steps + 1):
            t = math.radians(a + 90 * i / steps)
            pts.append((cx + r * math.cos(t), cy + r * math.sin(t)))
    return pts


def circle(x, y, r, steps=36):
    return [(x + r * math.cos(2 * math.pi * i / steps), y + r * math.sin(2 * math.pi * i / steps)) for i in range(steps)]


class Icon:
    """x runs down-right, y runs down-left, z runs up. Things are painted in the order they are added."""

    def __init__(self):
        self.out, self.grads, self.o = [], {}, (0, 0, 0)

    def p(self, x, y, z):
        x, y, z = x + self.o[0], y + self.o[1], z + self.o[2]
        return (x - y) * C, (x + y) / 2 - z

    def raw(self, s):
        self.out.append(s)

    def grad(self, a, b):
        return f'url(#{self.grads.setdefault((a, b), "g" + str(len(self.grads)))})'

    def poly(self, pts, fill, extra=''):
        d = 'M' + 'L'.join(f'{n(a)} {n(b)}' for a, b in pts) + 'z'
        self.raw(f'<path d="{d}" fill="{fill}"{extra}/>')

    def ext(self, axis, outline, start, length, col):
        """Pushes a flat outline along an axis and paints the sides that can be seen."""
        put = {'z': lambda a, b, c: (a, b, c), 'y': lambda a, b, c: (a, c, b), 'x': lambda a, b, c: (c, a, b)}[axis]
        area = sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(outline, outline[1:] + outline[:1]))
        sides = []
        for a, b in zip(outline, outline[1:] + outline[:1]):
            na, nb = (b[1] - a[1], a[0] - b[0]) if area > 0 else (a[1] - b[1], b[0] - a[0])
            size = math.hypot(na, nb)
            if size < 1e-6 or na + nb <= 1e-6:
                continue
            c = lit(col, put(na / size, nb / size, 0))
            quad = [self.p(*put(*q)) for q in ((*a, start), (*b, start), (*b, start + length), (*a, start + length))]
            sides.append((sum(q[1] for q in quad), quad, c))
        for _, quad, c in sorted(sides, key=lambda s: s[0]):
            self.poly(quad, c, f' stroke="{c}" stroke-width=".5"')
        c = lit(col, put(0, 0, 1))
        self.poly([self.p(*put(a, b, start + length)) for a, b in outline], self.grad(mix(c, '#ffffff', .22), c))

    def box(self, x, y, z, w, d, h, col, r=2):
        self.ext('z', rrect(x, y, w, d, r), z, h, col)

    def cyl(self, x, y, z, r, h, col):
        self.ext('z', circle(x, y, r), z, h, col)

    def panel(self, x, y, z, w, h, d, col, r=3):
        """A sheet standing upright, facing down-left."""
        self.ext('y', rrect(x, z, w, h, r), y, d, col)

    def face(self, axis, x, y, z, s):
        """Flat drawing on a face: on top ('z'), facing down-left ('y') or facing down-right ('x')."""
        a, b = self.p(x, y, z)
        m = {'z': f'{C:.3f} .5 -{C:.3f} .5', 'y': f'{C:.3f} .5 0 1', 'x': f'{C:.3f} -.5 0 1'}[axis]
        self.raw(f'<g transform="matrix({m} {n(a)} {n(b)})">{s}</g>')

    def base(self, col):
        self.raw(f'<ellipse cx="0" cy="14" rx="46" ry="26" fill="{col}" opacity=".3" filter="url(#blur)"/>')
        self.box(-32, -32, -7, 64, 64, 7, mix('#121a33', col, .3), 11)
        self.out.pop()
        self.poly([self.p(a, b, 0) for a, b in rrect(-32, -32, 64, 64, 11)], self.grad(mix('#1a2342', col, .5), mix('#141b36', col, .22)))
        self.face('z', -32, -32, 0, f'<rect x="3.5" y="3.5" width="57" height="57" rx="8.5" fill="{col}" fill-opacity=".14" stroke="{col}" stroke-width="1.3"/>')

    def bits(self, *cubes):
        for x, y, z, s, col in cubes:
            self.box(x, y, z, s, s, s, col, .8)

    def svg(self, box, style=''):
        defs = ''.join(f'<linearGradient id="{i}" x1="0" y1="0" x2="1" y2="1"><stop stop-color="{a}"/><stop offset="1" stop-color="{b}"/></linearGradient>' for (a, b), i in self.grads.items())
        return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{box}">{style}<defs><filter id="blur" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="7"/></filter>{defs}</defs>{"".join(self.out)}</svg>\n'


# ---- things -------------------------------------------------------------
def hdd(i, x=-22, y=-22, z=0, col=STEEL, w=44, d=44, h=9):
    i.box(x, y, z, w, d, h, col, 4)
    i.cyl(x + w * .46, y + d * .43, z + h, 16, 1.2, WHITE)
    i.cyl(x + w * .46, y + d * .43, z + h + 1.2, 5, 1.6, STEEL)
    i.face('z', x, y, z + h + 1.3, f'<path d="M{w - 7} {d - 7}L{w * .56} {d * .6}" stroke="#46546e" stroke-width="3.4" stroke-linecap="round"/><circle cx="{w - 7}" cy="{d - 7}" r="4" fill="#46546e"/>')
    i.face('y', x, y + d, z + h, f'<rect x="6" y="3.2" width="13" height="2.6" rx="1.3" fill="{GREEN}"/>')


def slab(i, x, y, z, w, d, h, col, light=GREEN):
    i.box(x, y, z, w, d, h, col, 3)
    i.face('y', x, y + d, z + h, f'<circle cx="7" cy="{h / 2}" r="1.7" fill="{light}"/><path d="M13 {h / 2}h{w - 20}" stroke="#fff" stroke-opacity=".45" stroke-width="1.8" stroke-linecap="round"/>')


def sheet(i, x, y, z, col=WHITE, w=26, h=34, ink='#7f93b5', head=BLUE):
    i.panel(x, y, z, w, h, 2.4, col, 2.5)
    i.face('y', x, y + 2.4, z + h, f'<rect x="4.5" y="5" width="{w * .42:.1f}" height="4" rx="1.5" fill="{head}"/>' + ''.join(f'<path d="M4.5 {t}h{w - (9 if t < 24 else 15)}" stroke="{ink}" stroke-width="2" stroke-linecap="round"/>' for t in (14, 19, 24, 29) if t < h - 3))


def folder(i, x, y, z, col=YELLOW, w=42, h=28):
    i.panel(x, y, z, 17, h + 5, 3, mix(col, '#7a3b00', .22), 3)
    i.panel(x, y, z, w, h, 3, mix(col, '#7a3b00', .22), 3)
    sheet(i, x + 6, y + 4, z + 4, WHITE, 29, h + 5)
    i.panel(x, y + 8, z, w, h - 5, 3, col, 3)


def lock(i, x, y, z, col=YELLOW, s=1.0):
    w, h = 24 * s, 19 * s
    for off, c in ((3, '#5d6c88'), (6, '#c3cfe4')):
        i.face('y', x, y + off, z + h, f'<path d="M{5 * s} 1V{-6 * s}a{7 * s} {7 * s} 0 0 1 {14 * s} 0V1" fill="none" stroke="{c}" stroke-width="{4 * s}"/>')
    i.panel(x, y, z, w, h, 9, col, 3)
    i.face('y', x, y + 9, z + h, f'<circle cx="{w / 2}" cy="{h * .42}" r="{2.9 * s}" fill="#3b2a10"/><path d="M{w / 2} {h * .45}v{5.5 * s}" stroke="#3b2a10" stroke-width="{2.6 * s}" stroke-linecap="round"/>')


def shield(i, x, y, z, col=GREEN, s=1.0, mark='M10 19l6 6 11-12'):
    pts = [(18, 44), (34, 38), (34, 22), (31, 12), (25, 5), (18, 0), (11, 5), (5, 12), (2, 22), (2, 38)]
    i.ext('y', [(x + a * s, z + b * s) for a, b in pts], y, 6, col)
    i.face('y', x, y + 6, z + 44 * s, f'<path d="{mark}" transform="scale({s})" fill="none" stroke="#fff" stroke-width="4.6" stroke-linecap="round" stroke-linejoin="round"/>')


def lens(i, x, y, z, col=BLUE, s=1.0):
    for off, c in ((0, mix(col, '#0b1020', .4)), (3, col)):
        i.face('y', x, y + off, z, f'<g transform="scale({s})"><path d="M27 27l11 11" stroke="{c}" stroke-width="7" stroke-linecap="round"/><circle cx="17" cy="17" r="13" fill="#cfeaff" fill-opacity=".28" stroke="{c}" stroke-width="5"/><path d="M10 15a8 8 0 0 1 6-6" stroke="#fff" stroke-width="2.5" fill="none" stroke-linecap="round"/></g>')


def alert(i, x, y, z, col=YELLOW, s=1.0):
    i.ext('y', [(x + a * s, z + b * s) for a, b in ((0, 1), (1, 0), (27, 0), (28, 1), (15, 25), (13, 25))], y, 4, col)
    i.face('y', x, y + 4, z + 25 * s, f'<path d="M{14 * s} {9 * s}v{7 * s}M{14 * s} {20.5 * s}v.1" stroke="#3b2a10" stroke-width="{3.4 * s}" stroke-linecap="round"/>')


def monitor(i, x, y, z, w=50, h=34, col=SLATE, art=''):
    i.box(x + w / 2 - 11, y - 4, z, 22, 15, 2.5, STEEL, 3)
    i.box(x + w / 2 - 4, y, z + 2.5, 8, 4, 7, STEEL, 1)
    i.panel(x, y, z + 8, w, h, 4, col, 3)
    i.face('y', x, y + 4, z + 8 + h, f'<rect x="3" y="3" width="{w - 6}" height="{h - 6}" rx="1.5" fill="#16233f"/>{art}')


def usb(i, x=-10, y=-24, z=0, col=BLUE):
    i.box(x + 4, y + 34, z + 2, 12, 15, 5, WHITE, 1)
    i.face('z', x + 4, y + 34, z + 7, '<path d="M3 9h2M7.5 9h2" stroke="#46546e" stroke-width="2"/>')
    i.box(x, y, z, 20, 35, 10, col, 5)
    i.face('z', x, y, z + 10, f'<rect x="5" y="7" width="10" height="17" rx="2.5" fill="#fff" fill-opacity=".35"/><circle cx="10" cy="29" r="1.8" fill="{GREEN}"/>')


def card(i, x, y, z, col=ORANGE):
    i.ext('y', [(x, z), (x + 30, z), (x + 30, z + 40), (x + 9, z + 40), (x, z + 31)], y, 5, col)
    i.face('y', x, y + 5, z + 40, '<path d="M11 4v7M16 4v7M21 4v7M26 4v7" stroke="#ffe9b8" stroke-width="2.8"/><rect x="4" y="16" width="22" height="19" rx="2" fill="#fff" fill-opacity=".85"/><path d="M8 22h14M8 28h9" stroke="#8b5a2b" stroke-width="2.2" stroke-linecap="round"/>')


# ---- icons --------------------------------------------------------------
def deleted(i):
    i.base(YELLOW); folder(i, -20, -8, 2); i.bits((22, -20, 28, 6, CYAN), (-27, 14, 6, 6, PINK), (24, -4, 44, 4, YELLOW))
def format_(i):
    i.base(CYAN); hdd(i); i.bits((-14, 0, 28, 8, CYAN), (2, -14, 36, 6, BLUE), (4, 6, 24, 6, VIOLET), (14, -4, 46, 4, CYAN))
def recycle(i):
    i.base(GREEN)
    i.ext('z', circle(0, 0, 15), 0, 4, mix(GREEN, '#0b1020', .3)); i.cyl(0, 0, 3, 18, 27, GREEN)
    a, b = i.p(0, 0, 30)
    i.raw(f'<g stroke="#fff" stroke-opacity=".38" stroke-width="2.6" stroke-linecap="round"><path d="M{n(a - 13)} {n(b + 17)}v19M{n(a - 4.5)} {n(b + 20)}v20M{n(a + 4.5)} {n(b + 20)}v20M{n(a + 13)} {n(b + 17)}v19"/></g>')
    i.cyl(0, 0, 30, 20, 3, mix(GREEN, '#ffffff', .25)); i.cyl(0, 0, 33.1, 16, .3, '#0e3b32')
    sheet(i, -13, -3, 34, WHITE, 22, 24, head=GREEN)
def ransom(i):
    i.base(RED); sheet(i, -22, -18, 2, mix(WHITE, RED, .12), 32, 44, head=RED); lock(i, -4, 6, 2, RED)
def failing(i):
    i.base(ORANGE); hdd(i); alert(i, -12, 6, 24, YELLOW, 1.05)
def locked(i):
    i.base(YELLOW); hdd(i, col=SLATE); lock(i, -13, 2, 14, YELLOW, 1.05)
def boot(i):
    i.base(BLUE); monitor(i, -27, -2, 0, 54, 36, SLATE, f'<path d="M27 9v7a9 9 0 1 1-9 0" transform="translate(6 -1) scale(.8 1)" fill="none" stroke="{CYAN}" stroke-width="3.4" stroke-linecap="round" opacity="0"/><path d="M20.5 12.500a9.5 9.5 0 1 0 13 0M27 8v10" fill="none" stroke="{CYAN}" stroke-width="3.4" stroke-linecap="round"/>'); i.bits((20, 14, 0, 7, ORANGE))
def drive(i):
    i.base(BLUE); hdd(i, h=11); i.bits((-28, 20, 12, 5, CYAN))
def ssd(i):
    i.base(VIOLET); i.box(-17, -24, 2, 34, 48, 7, VIOLET, 4)
    i.face('z', -17, -24, 9, '<rect x="5" y="6" width="24" height="25" rx="3" fill="#fff" fill-opacity=".9"/><path d="M10 13h14M10 19h9" stroke="#8b5cf6" stroke-width="2.6" stroke-linecap="round"/><path d="M8 38v5M13 38v5M18 38v5M23 38v5" stroke="#ffe08a" stroke-width="2.8"/>')
    i.bits((20, -28, 22, 6, PINK), (24, -14, 14, 4, CYAN))
def stick(i):
    i.base(CYAN); usb(i, -10, -26, 5, BLUE); i.bits((14, -22, 24, 6, CYAN), (-26, 6, 14, 5, YELLOW))
def memcard(i):
    i.base(ORANGE); card(i, -19, 2, 2, ORANGE); i.box(4, -24, 2, 20, 26, 4, PINK, 2)
    i.face('z', 4, -24, 6, '<path d="M4 20v3M8 20v3M12 20v3M16 20v3" stroke="#ffe9b8" stroke-width="2.2"/>')
def raid(i):
    i.base(GREEN)
    for k, c in enumerate((SLATE, BLUE, CYAN, GREEN)):
        slab(i, -21, -19, 1 + 12 * k, 42, 38, 9.5, c, YELLOW if k == 1 else '#b8ffe0')
def vm(i):
    i.base(PINK)
    i.box(-20, -20, 1, 40, 40, 5, SLATE, 4); i.box(-11, -11, 12, 22, 22, 22, PINK, 3)
    q = [i.p(*v) for v in ((-20, -20, 48), (20, -20, 48), (20, 20, 48), (-20, 20, 48))]; w = [i.p(*v) for v in ((20, -20, 6), (20, 20, 6), (-20, 20, 6))]
    d = 'M' + 'L'.join(f'{n(a)} {n(b)}' for a, b in q) + 'z' + ''.join(f'M{n(q[k + 1][0])} {n(q[k + 1][1])}L{n(w[k][0])} {n(w[k][1])}' for k in range(3))
    i.raw(f'<path d="{d}" fill="{CYAN}" fill-opacity=".1" stroke="{CYAN}" stroke-width="1.8" stroke-linejoin="round" stroke-dasharray="4 3"/>')
def tape(i):
    i.base(YELLOW); i.box(-24, -19, 3, 48, 38, 11, SLATE, 4)
    i.face('z', -24, -19, 14, f'<rect x="5" y="5" width="38" height="28" rx="3" fill="{YELLOW}"/><rect x="9" y="12" width="30" height="14" rx="7" fill="#2a3346"/><circle cx="16" cy="19" r="4.5" fill="#fff"/><circle cx="32" cy="19" r="4.5" fill="#fff"/><circle cx="16" cy="19" r="1.8" fill="#2a3346"/><circle cx="32" cy="19" r="1.8" fill="#2a3346"/>')
    i.bits((-28, 16, 24, 5, ORANGE), (20, -26, 24, 6, CYAN))
def disc(i):
    i.base(PINK)
    for z, c in ((3, SLATE), (15, VIOLET)):
        i.cyl(0, 0, z, 24, 2.5, c)
    i.face('z', 0, 0, 17.5, f'<circle r="22" fill="url(#rain)"/><circle r="8" fill="#fff" fill-opacity=".85"/><circle r="4" fill="#38285f"/>')
    i.raw(f'<defs><linearGradient id="rain"><stop stop-color="{CYAN}"/><stop offset=".45" stop-color="{WHITE}"/><stop offset=".7" stop-color="{PINK}"/><stop offset="1" stop-color="{YELLOW}"/></linearGradient></defs>')
def photo(i):
    i.base(CYAN); i.panel(-15, -16, 5, 36, 32, 3, VIOLET, 3); i.panel(-25, 2, 2, 46, 36, 4, WHITE, 3)
    i.face('y', -25, 6, 38, f'<rect x="4" y="4" width="38" height="28" rx="2" fill="#5cc8ff"/><circle cx="33" cy="11" r="4" fill="{YELLOW}"/><path d="M4 30V24l11-11 10 11 5-5 12 10v1a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z" fill="{GREEN}"/>')
def video(i):
    i.base(RED); i.panel(-26, -2, 4, 52, 36, 5, RED, 5); i.face('y', -26, 3, 40, '<path d="M20 10l16 8.5-16 8.500z" fill="#fff" stroke="#fff" stroke-width="3" stroke-linejoin="round"/>')
    i.box(-22, 14, 1, 44, 7, 2.5, SLATE, 1); i.box(-22, 14, 1, 26, 7, 3.5, ORANGE, 1)
def audio(i):
    i.base(VIOLET); i.box(-17, -13, 0, 34, 26, 46, VIOLET, 5)
    i.face('y', -17, 13, 46, '<circle cx="17" cy="30" r="11" fill="#22183f"/><circle cx="17" cy="30" r="5" fill="#ec4899"/><circle cx="17" cy="11" r="5.5" fill="#22183f"/><circle cx="17" cy="11" r="2.2" fill="#22c7ee"/>')
    i.bits((22, -18, 20, 6, PINK), (24, -8, 38, 4, CYAN))
def document(i):
    i.base(BLUE); sheet(i, -8, -20, 4, mix(WHITE, BLUE, .25), 30, 42); sheet(i, -16, -7, 3, mix(WHITE, BLUE, .1), 30, 42, head=GREEN); sheet(i, -24, 6, 2, WHITE, 30, 42, head=BLUE)
def mail(i):
    i.base(ORANGE); i.panel(-26, 0, 6, 52, 34, 5, WHITE, 3)
    i.face('y', -26, 5, 40, f'<path d="M3 3l23 18L49 3" fill="none" stroke="{ORANGE}" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/><path d="M4 30l14-13M48 30L34 17" stroke="#b9c7e2" stroke-width="2.6" stroke-linecap="round"/>')
    i.cyl(24, 14, 0, 7, 5, RED)
def archive(i):
    i.base(YELLOW); i.box(-20, -20, 1, 40, 40, 26, ORANGE, 3); i.box(-22, -22, 27, 44, 44, 7, YELLOW, 3)
    i.face('z', -22, -22, 34, '<path d="M22 2v40" stroke="#7a4a10" stroke-width="5" stroke-dasharray="3 3"/>'); i.face('y', -20, 20, 27, '<rect x="14" y="5" width="12" height="13" rx="2" fill="#fff" fill-opacity=".85"/><path d="M20 9v5" stroke="#b3541e" stroke-width="2.6" stroke-linecap="round"/>')
def safe(i):
    i.base(GREEN); i.box(-22, -22, 1, 44, 44, 7, SLATE, 4); shield(i, -18, -2, 9, GREEN, 1.0)
def copy(i):
    i.base(CYAN); hdd(i, -27, -6, 1, STEEL, 32, 32, 7); hdd(i, -3, -30, 18, CYAN, 32, 32, 7)
    q = [i.p(*v) for v in ((-8, 4, 26), (-8, -16, 40), (0, -20, 42))]
    i.raw(f'<path d="M{n(q[0][0])} {n(q[0][1] - 6)}q4-18 20-17l-5-4m5 4l-5 5" fill="none" stroke="{YELLOW}" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/>')
def chip(i):
    i.base(VIOLET)
    i.face('z', -30, -30, 0, ''.join(f'<path d="M{a} 6v48M6 {a}h48" stroke="#ffd36b" stroke-width="2.4" stroke-linecap="round"/>' for a in (21, 27, 33, 39)))
    i.box(-19, -19, 2, 38, 38, 9, VIOLET, 4)
    i.face('z', -19, -19, 11, '<rect x="6" y="6" width="26" height="26" rx="4" fill="#fff" fill-opacity=".18"/><path d="M19 9l2.6 7.400L29 19l-7.4 2.600L19 29l-2.6-7.400L9 19l7.4-2.600z" fill="#fff"/>')
    i.bits((-28, -28, 26, 6, PINK), (22, -10, 30, 5, CYAN))
def evidence(i):
    i.base(BLUE); sheet(i, -24, -16, 2, WHITE, 32, 44, head=RED); lens(i, -10, 12, 40, BLUE, 1.0)
def private(i):
    i.base(PINK); monitor(i, -27, -8, 0, 54, 36, SLATE, ''); lock(i, -8, 10, 2, PINK, .95)
def grow(i):
    i.base(ORANGE)
    for x, y, z, c in ((-20, -20, 0, BLUE), (2, -20, 0, VIOLET), (-20, -20, 19, CYAN), (-20, 2, 0, GREEN), (2, 2, 0, ORANGE), (4, 4, 28, YELLOW)):
        i.box(x, y, z, 18, 18, 18, c, 3)
def repair(i):
    i.base(GREEN); i.box(-22, -22, 1, 44, 44, 9, STEEL, 4)
    i.face('z', -22, -22, 10, '<path d="M4 15h36M4 29h36M15 4v36M29 4v36" stroke="#3a475e" stroke-opacity=".55" stroke-width="1.5"/><rect x="16" y="16" width="12" height="12" fill="#1a2236"/>')
    i.box(-5.5, -5.5, 26, 11, 11, 9, GREEN, 1.5)
    i.face('z', 0, 0, 10.2, ''); a, b = i.p(0, 0, 24); i.raw(f'<path d="M{n(a)} {n(b)}v8" stroke="#fff" stroke-width="2" stroke-dasharray="2 2.5"/>')
    i.bits((22, -24, 20, 5, YELLOW))
def tidy(i):
    i.base(CYAN); sheet(i, -2, -20, 3, mix(WHITE, CYAN, .3), 28, 38, head=CYAN); sheet(i, -24, 0, 3, WHITE, 28, 38, head=BLUE); i.cyl(12, 18, 0, 11, 5, GREEN)
    i.face('z', 12, 18, 5, '<path d="M-5 0l3.5 4 7-7.5" fill="none" stroke="#fff" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/>')
def windows(i):
    i.base(BLUE); i.panel(-22, 0, 4, 44, 44, 5, BLUE, 4); i.face('y', -22, 5, 48, '<path d="M8 8h13v13H8zM24 8h13v13H24zM8 24h13v13H8zM24 24h13v13H24z" fill="#fff"/>')
def mac(i):
    i.base(STEEL); i.box(-26, -4, 1, 52, 32, 3, STEEL, 4); i.face('z', -26, -4, 4, '<path d="M6 7h40M6 12h40M6 17h40" stroke="#46546e" stroke-width="2.8" stroke-dasharray="3 1.5"/><rect x="18" y="21.5" width="16" height="7.5" rx="1.5" fill="#46546e" fill-opacity=".5"/>')
    i.panel(-26, -7, 4, 52, 36, 3, SLATE, 3); i.face('y', -26, -4, 40, f'<rect x="3" y="3" width="46" height="30" rx="1.5" fill="{VIOLET}"/><path d="M3 26c14-14 26 4 46-12v17.500a1.5 1.5 0 0 1-1.5 1.500h-43A1.5 1.5 0 0 1 3 31.500z" fill="{PINK}"/>')


ICONS = {f.__name__.rstrip('_'): f for f in (deleted, format_, recycle, ransom, failing, locked, boot, drive, ssd, stick, memcard, raid, vm, tape, disc, photo, video, audio, document, mail, archive, safe, copy, chip, evidence, private, grow, repair, tidy, windows, mac)}


def partition(i):
    i.base(VIOLET)
    i.box(-24, -20, 2, 14, 40, 12, BLUE, 3)
    i.face('z', -7, -20, 1, f'<rect x="0" y="0" width="14" height="40" rx="3" fill="none" stroke="{PINK}" stroke-width="1.8" stroke-dasharray="3 2.5"/>')
    i.box(10, -20, 2, 14, 40, 12, CYAN, 3)
    i.box(-7, -20, 27, 14, 40, 12, PINK, 3)
    i.face('z', -7, -20, 39, '<path d="M7 12v15M2.5 22.500l4.5 5 4.5-5" stroke="#fff" stroke-width="2.6" fill="none" stroke-linecap="round" stroke-linejoin="round"/>')
ICONS['partition'] = partition


def camera(i):
    i.base(YELLOW)
    i.panel(-24, -4, 4, 48, 32, 14, SLATE, 5)
    i.box(-9, -2, 36, 18, 10, 6, SLATE, 2)
    i.face('y', -24, 10, 36, f'<rect x="3" y="4" width="9" height="5" rx="1.5" fill="{YELLOW}"/><circle cx="26" cy="17" r="12.5" fill="{WHITE}"/><circle cx="26" cy="17" r="10" fill="{BLUE}"/><circle cx="26" cy="17" r="6" fill="{CYAN}"/><circle cx="23" cy="14" r="2.4" fill="#fff"/>')
    i.box(24, 18, 2, 7, 7, 7, PINK, 1)


ICONS['camera'] = camera


def bubble(i, x, y, z, col, art):
    i.panel(x, y, z, 46, 30, 4, col, 7)
    i.ext('y', [(x + 9, z + 1), (x + 19, z + 1), (x + 9, z - 7)], y, 4, col)
    i.face('y', x, y + 4, z + 30, art)


def picture(i):
    i.panel(-25, 2, 2, 46, 36, 4, WHITE, 3)
    i.face('y', -25, 6, 38, f'<rect x="4" y="4" width="38" height="28" rx="2" fill="#5cc8ff"/><circle cx="33" cy="11" r="4" fill="{YELLOW}"/><path d="M4 30V24l11-11 10 11 5-5 12 10v1a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z" fill="{GREEN}"/>')


def film(i):
    i.panel(-26, -2, 0, 48, 34, 5, PINK, 5)
    i.face('y', -26, 3, 34, '<path d="M19 9.5l15 7.5-15 8z" fill="#fff" stroke="#fff" stroke-width="3" stroke-linejoin="round"/>')


# Each scene of the slider is three pictures of the same size. The page stacks them at different depths.
def layer(paint):
    i = Icon()

    def at(x, y, scale, draw, cls=''):
        i.raw(f'<g transform="translate({x} {y}) scale({scale})"><g class="{cls}">')
        draw()
        i.raw('</g></g>')
    paint(i, at)
    style = '<style>.f1,.f2,.f3{animation:f 6s ease-in-out infinite}.f2{animation-duration:7.5s;animation-delay:-2s}.f3{animation-duration:8.5s;animation-delay:-4s}.dash{animation:d 3s linear infinite}.blink{animation:b 1.6s ease-in-out infinite}@keyframes f{50%{transform:translateY(-5px)}}@keyframes d{to{stroke-dashoffset:-22}}@keyframes b{50%{opacity:.25}}@media(prefers-reduced-motion:reduce){*{animation:none!important}}</style>'
    return i.svg('-300 -260 600 520', style)


def ground(col, rim, a, b):
    def paint(i, at):
        i.raw(f'<ellipse cx="0" cy="96" rx="190" ry="86" fill="{col}" opacity=".5" filter="url(#wide)"/><filter id="wide" x="-50%" y="-60%" width="200%" height="220%"><feGaussianBlur stdDeviation="30"/></filter>')

        def slab_():
            i.box(-46, -46, -8, 92, 92, 6, mix(DARK, col, .35), 12)
            i.out.pop()
            i.poly([i.p(x, y, -2) for x, y in rrect(-46, -46, 92, 92, 12)], i.grad(a, b))
            i.face('z', -46, -46, -2, f'<rect x="4" y="4" width="84" height="84" rx="9" fill="{col}" fill-opacity=".12" stroke="{rim}" stroke-width=".8"/><path class="dash" d="M4 22H-12M4 66H-22M88 30h16M88 70h22M24 88v18M68 88v14" stroke="{rim}" stroke-width=".9" stroke-dasharray="3 2"/>')
        at(0, 78, 3.1, slab_)
    return paint


def wires(i, col, d):
    i.raw(f'<path class="dash" d="{d}" fill="none" stroke="{col}" stroke-width="2" stroke-dasharray="4 7" stroke-linecap="round" opacity=".75"/>')


def cubes(i, at, *items):
    for k, (x, y, s, c) in enumerate(items):
        at(x, y, 1, lambda: i.box(0, 0, 0, s, s, s, c, 2), f'f{k % 3 + 1}')


def files_2(i, at):
    at(0, 78, 3.1, lambda: hdd(i, -30, -30, 0, STEEL, 60, 60, 12))
    wires(i, CYAN, 'M-30 40C-60-20-130-20-150-70M10 20C0-60-10-90-20-150M50 40c50-60 90-60 130-120M80 80c60-10 110-10 160-20M-80 90c-60 0-90 10-140 10')


def files_3(i, at):
    at(-165, -80, 2.0, lambda: folder(i, -20, -8, 0), 'f1')
    at(0, -150, 1.9, lambda: picture(i), 'f2')
    at(178, -76, 1.8, lambda: film(i), 'f3')
    at(240, 70, 1.55, lambda: shield(i, -18, -2, 0, GREEN), 'f2')
    at(-232, 96, 1.55, lambda: sheet(i, -15, 0, 0, WHITE, 30, 40, head=BLUE), 'f3')
    cubes(i, at, (95, -178, 14, CYAN), (-95, -165, 11, PINK), (268, -20, 12, YELLOW), (-262, 0, 12, VIOLET))


def ransom_2(i, at):
    def paper():
        sheet(i, -24, -20, 0, mix(WHITE, RED, .1), 38, 52, head=RED)
        lock(i, -8, 8, 0, RED, 1.25)
    at(10, 84, 3.5, paper)
    wires(i, YELLOW, 'M-60 60c-60-10-90-40-120-90M80 70c50-10 80-40 110-90M-70 110c-60 10-90 10-130 0')


def ransom_3(i, at):
    at(-190, -70, 2.0, lambda: folder(i, -20, -8, 0, CYAN), 'f1')
    at(205, -70, 2.1, lambda: shield(i, -18, -2, 0, GREEN), 'f2')
    at(-225, 92, 1.5, lambda: sheet(i, -15, 0, 0, WHITE, 30, 40, head=GREEN), 'f3')
    at(228, 86, 1.6, lambda: picture(i), 'f1')
    cubes(i, at, (110, -185, 15, RED), (-70, -205, 12, ORANGE), (270, -5, 11, YELLOW), (-265, 0, 12, PINK), (-110, -140, 9, RED))


def raid_2(i, at):
    def stack():
        for k, c in enumerate((SLATE, BLUE)):
            slab(i, -30, -27, 1 + 15 * k, 60, 54, 12, c, YELLOW if k else '#b8ffe0')
        i.face('z', -30, -27, 33, f'<rect class="blink" x="2" y="2" width="56" height="50" rx="4" fill="{GREEN}" fill-opacity=".18" stroke="{GREEN}" stroke-width="1.5" stroke-dasharray="4 3"/>')
        slab(i, -30, -27, 52, 60, 54, 12, CYAN, '#b8ffe0')
        slab(i, -30, -27, 67, 60, 54, 12, VIOLET, '#b8ffe0')
    at(0, 92, 2.55, stack)
    wires(i, GREEN, 'M90 10c50-6 70-30 100-60')


def raid_3(i, at):
    at(205, -40, 1.75, lambda: slab(i, -30, -27, 0, 60, 54, 12, GREEN, '#ffffff'), 'f1')
    at(-215, -60, 1.9, lambda: folder(i, -20, -8, 0), 'f2')
    at(-215, 100, 1.6, lambda: film(i), 'f3')
    at(232, 104, 1.5, lambda: sheet(i, -15, 0, 0, WHITE, 30, 40, head=BLUE), 'f2')
    cubes(i, at, (130, -165, 14, GREEN), (-125, -175, 12, CYAN), (268, 20, 11, YELLOW), (-268, 20, 12, VIOLET))


def ai_2(i, at):
    def core():
        i.face('z', -44, -44, 0, ''.join(f'<path d="M{a} 5v78M5 {a}h78" stroke="#ffd36b" stroke-width="2.4" stroke-linecap="round"/>' for a in (29, 36.5, 44, 51.5, 59)))
        i.box(-28, -28, 3, 56, 56, 13, VIOLET, 6)
        i.box(-19, -19, 16, 38, 38, 4, mix(VIOLET, WHITE, .25), 5)
        i.face('z', -19, -19, 20, '<path class="blink" d="M19 3l4.2 11.8L35 19l-11.8 4.2L19 35l-4.2-11.8L3 19l11.8-4.2z" fill="#fff"/>')
    at(0, 78, 3.1, core)
    wires(i, PINK, 'M0 10C0-50 0-90 0-120M-70 40c-50-20-80-50-110-90M70 40c50-20 80-50 110-90')


def ai_3(i, at):
    at(-185, -70, 2.0, lambda: bubble(i, -23, 0, 0, PINK, '<g fill="#fff"><circle cx="13" cy="15" r="3.4"/><circle cx="23" cy="15" r="3.4"/><circle cx="33" cy="15" r="3.4"/></g>'), 'f1')
    at(5, -125, 2.0, lambda: bubble(i, -23, 0, 0, WHITE, f'<path d="M8 9h30M8 15h24M8 21h17" stroke="{VIOLET}" stroke-width="3" stroke-linecap="round"/>'), 'f2')
    at(200, -60, 1.9, lambda: sheet(i, -15, 0, 0, WHITE, 30, 40, head=GREEN), 'f3')
    at(215, 72, 1.5, lambda: lens(i, -18, 0, 36, CYAN), 'f1')
    at(-222, 92, 1.5, lambda: picture(i), 'f2')
    cubes(i, at, (110, -180, 14, YELLOW), (-105, -190, 12, CYAN), (270, 0, 12, PINK), (-268, 5, 11, ORANGE))


SCENES = {
    'files': (ground(BLUE, CYAN, '#2b4a9e', '#1b2350'), files_2, files_3),
    'ransom': (ground(RED, ORANGE, '#8a2b4b', '#3a1a3f'), ransom_2, ransom_3),
    'raid': (ground(GREEN, GREEN, '#1f7567', '#14323f'), raid_2, raid_3),
    'ai': (ground(VIOLET, PINK, '#5a3bb0', '#271f5c'), ai_2, ai_3),
}

OUT.mkdir(exist_ok=True)
for name, draw in ICONS.items():
    icon = Icon()
    draw(icon)
    (OUT / f'{name}.svg').write_text(icon.svg('-62 -72 124 122'), 'utf-8', newline='\n')
for name, paints in SCENES.items():
    for k, paint in enumerate(paints, 1):
        (OUT / f'scene-{name}-{k}.svg').write_text(layer(paint), 'utf-8', newline='\n')
print(len(ICONS), 'icons,', len(SCENES), 'scenes')
