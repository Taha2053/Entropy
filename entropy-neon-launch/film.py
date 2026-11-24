"""Original procedural neon launch film. No browser, footage, fonts or samples."""
import json
import math
from pathlib import Path
import subprocess
import wave

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

ROOT = Path(__file__).resolve().parent
OUT = ROOT / 'out'
OUT.mkdir(exist_ok=True)
W, H, FPS, DUR = 1920, 1080, 30, 30
BEAT = 60 / 128
BLUE, RED, WHITE = (54, 105, 255), (255, 75, 34), (202, 223, 255)
# Open monoline capitals, authored for these signs; each slash separates tubes.
GLYPHS = {
'A':'0,1 .5,0 1,1/.2,.6 .8,.6', 'C':'1,.1 .75,0 .2,0 0,.2 0,.8 .2,1 1,1',
'D':'0,0 .65,0 1,.25 1,.75 .65,1 0,1 0,0',
'E':'1,0 0,0 0,1 1,1/0,.5 .8,.5', 'F':'0,1 0,0 1,0/0,.5 .8,.5',
'G':'1,.1 .2,0 0,.2 0,.8 .2,1 1,1 1,.5 .6,.5',
'H':'0,0 0,1/1,0 1,1/0,.5 1,.5', 'I':'.5,0 .5,1',
'J':'1,0 1,.8 .8,1 .2,1 0,.8', 'L':'0,0 0,1 1,1',
'M':'0,1 0,0 .5,.5 1,0 1,1', 'N':'0,1 0,0 1,1 1,0',
'O':'.2,0 .8,0 1,.2 1,.8 .8,1 .2,1 0,.8 0,.2 .2,0',
'P':'0,1 0,0 .8,0 1,.2 1,.4 .8,.5 0,.5',
'R':'0,1 0,0 .8,0 1,.2 1,.4 .8,.5 0,.5/.5,.5 1,1',
'S':'1,0 .2,0 0,.2 .2,.5 .8,.5 1,.8 .8,1 0,1',
'T':'0,0 1,0/.5,0 .5,1', 'U':'0,0 0,.8 .2,1 .8,1 1,.8 1,0',
'V':'0,0 .5,1 1,0', 'Y':'0,0 .5,.5 1,0/.5,.5 .5,1',
'Z':'0,0 1,0 0,1 1,1', '.':'.5,.94 .5,1',
}

def ease(x):
    x = min(1, max(0, x))
    return x*x*(3-2*x)


def strike(t, start):
    d = t-start
    if d < 0:
        return 0
    if d < .05:
        return 1
    if d < .12:
        return 0
    if d < .17:
        return .7
    if d < .22:
        return 0
    return min(1, (d-.22)/.1)


def letters(text, x, y, height):
    advance = height*.85
    x -= (len(text)*advance-height*.2)/2
    result = []
    for ch in text:
        if ch != ' ':
            for stroke in GLYPHS[ch].split('/'):
                result.append([(x+float(p.split(',')[0])*height*.65,
                                y+float(p.split(',')[1])*height)
                               for p in stroke.split()])
        x += advance
    return result


def arc(cx, cy, r, a, b):
    return [(cx+r*math.cos(v), cy+r*math.sin(v))
            for v in np.linspace(a, b, 55)]


SIGNS = [
    ('JPG', 285, 225, 65, BLUE, 0),
    ('PNG', 1630, 225, 65, RED, BEAT),
    ('PDF', 285, 590, 65, RED, 2*BEAT),
    ('ZIP', 1630, 590, 65, BLUE, 3*BEAT),
    ('CONVERT', 480, 390, 50, WHITE, 4.6875),
    ('COMPRESS', 1420, 390, 42, WHITE, 9.375),
    ('ENTROPY', 960, 110, 92, BLUE, 22.5),
    ('YOUR FILES. YOUR MACHINE.', 960, 750, 36, WHITE, 22.5),
]


def background():
    image = Image.new('RGB', (W,H), (8,11,18))
    d = ImageDraw.Draw(image)
    for row,y in enumerate(range(0,870,36)):
        for x in range(-100, W, 140):
            x += (row%2)*70
            shade = 17+(row*7+x//140)%7
            d.rounded_rectangle((x+2,y+2,x+137,y+33),3,
                                fill=(shade,shade+2,shade+7))
    for x in (70, 1850):
        d.line((x,0,x,870), fill=(30,34,42), width=15)
        d.line((x-4,0,x-4,870), fill=(44,47,54), width=2)
    for text,x,y,h,col,start in SIGNS:
        width = len(text)*h*.85+55
        d.rounded_rectangle((x-width/2,y-28,x+width/2,y+h+28),12,
                            fill=(9,16,29),outline=(33,39,51),width=3)
        d.rectangle((x+width/2-34,y+h+32,x+width/2,y+h+55),fill=(34,36,42))
        d.line((x+width/2-15,y+h+55,x+width/2-15,860),fill=(11,12,18),width=3)
    d.ellipse((720,255,1200,735),fill=(8,15,27),outline=(40,45,56),width=4)
    return image


BASE = background()
RAIN = np.random.default_rng(81).random((210,3))


def render(t):
    image = BASE.copy()
    glass = Image.new('RGB',(W,H))
    emit = Image.new('RGB',(W,H))
    gd, ed, d = ImageDraw.Draw(glass), ImageDraw.Draw(emit), ImageDraw.Draw(image)

    def tube(points, color, power=1, width=8):
        points = [(round(x),round(y)) for x,y in points]
        gd.line(points,fill=(32,39,53),width=width+5,joint='curve')
        gd.line([(x-1,y-2) for x,y in points],fill=(67,75,91),width=2,joint='curve')
        if power > 0:
            c = tuple(round(v*power) for v in color)
            ed.line(points,fill=c,width=width+2,joint='curve')
            ed.line(points,fill=tuple(round((v*.35+160)*power) for v in color),
                    width=max(2,width//3),joint='curve')
        for px,py in (points[0],points[-1]):
            gd.ellipse((px-4,py-5,px+4,py+5),fill=(19,21,27))
        for px,py in points[::12]:
            d.line((px+5,py+3,px+10,py+8),fill=(61,64,72),width=2)

    shimmer = .97+.03*math.sin(t*math.tau*50)
    for text,x,y,h,color,start in SIGNS:
        power = strike(t,start)*shimmer
        for points in letters(text,x,y,h):
            tube(points,color,power,6 if h<55 else 9)
    for i in range(6):
        a = i*math.tau/6-math.pi/2+.035
        b = (i+1)*math.tau/6-math.pi/2-.035
        power = strike(t,15.9375+i*BEAT)
        points = arc(960,495,213,a,b)
        points += list(reversed(arc(960,495,100,a,b))) + [points[0]]
        tube(points, BLUE if i != 1 else WHITE,power,8)
    tube(arc(960,495,63,0,math.tau),WHITE,strike(t,18.75),6)
    # Quarter-note relay chasers are fixed circuits, not morphing artwork.
    for side in (-1,1):
        for i in range(7):
            x = 520+i*24 if side == -1 else 1240+i*24
            on = t>9.375 and (int(t/BEAT*4)%7==i or t>22.5)
            tube([(x,610),(x+12,622),(x,634)],BLUE,.9 if on else 0,5)
    image = Image.fromarray(np.maximum(np.asarray(image),np.asarray(glass)))
    spill = emit.resize((480,270)).filter(ImageFilter.GaussianBlur(12)).resize((W,H))
    halo = emit.filter(ImageFilter.GaussianBlur(10))
    rgb = np.asarray(image,dtype=np.float32)
    rgb += np.asarray(spill)*.85+np.asarray(halo)*.85+np.asarray(emit)*.9
    image = Image.fromarray(np.uint8(np.clip(rgb,0,255)))
    # Reflection is generated from the full facade before camera movement.
    reflection = image.crop((0,0,W,870)).transpose(Image.Transpose.FLIP_TOP_BOTTOM).resize((W,300))
    ref = np.asarray(reflection).copy()
    for y in range(210):
        shift = round(5*math.sin(y*.19+t*3)+2*math.sin(y*.7-t*5))
        ref[y] = np.roll(ref[y],shift,axis=0)
    ref = (ref[:210]*np.linspace(.5,.12,210)[:,None,None]).astype('uint8')
    image.paste(Image.fromarray(ref),(0,870))
    d = ImageDraw.Draw(image)
    for x,y,speed in RAIN:
        px = int((x*W-t*35)%W)
        py = int((y*H+t*(380+speed*180))%H)
        d.line((px,py,px-3,py+14),fill=(47,57,77),width=1)
    for i in range(12):
        phase = (t*.7+i*.173)%1
        x = (i*173+91)%W
        y = 910+(i*29)%150
        r = phase*35
        d.ellipse((x-r,y-r*.17,x+r,y+r*.17),outline=(28,37,54),width=1)
    # Four camera grammars: low rise, lateral truck, push, pull-and-rise.
    if t<4.6875:
        z, cx,cy = 1.12,960,620-100*ease(t/4.6875)
    elif t<9.375:
        z,cx,cy = 1.22,830+260*ease((t-4.6875)/4.6875),520
    elif t<14.0625:
        z,cx,cy = 1.1+.16*ease((t-9.375)/4.6875),1050,520
    elif t<22.5:
        z,cx,cy = 1.2-.12*ease((t-15.9375)/5.625),960,520
    else:
        z,cx,cy = 1.06-.06*ease((t-22.5)/7.5),960,540
    cw,ch = W/z,H/z
    left = min(W-cw,max(0,cx-cw/2))
    top = min(H-ch,max(0,cy-ch/2))
    return image.transform((W,H),Image.Transform.EXTENT,(left,top,left+cw,top+ch),Image.Resampling.BICUBIC)


def music():
    sr = 48000
    n = sr*DUR
    rng = np.random.default_rng(191)
    track = np.zeros((n,2),dtype=np.float64)

    def add(at, sound, gain=1, pan=0):
        begin = round(at*sr)
        size = min(len(sound),n-begin)
        if size<=0:
            return
        track[begin:begin+size,0] += sound[:size]*gain*math.sqrt((1-pan)/2)
        track[begin:begin+size,1] += sound[:size]*gain*math.sqrt((1+pan)/2)

    def tone(freq,duration,kind='bell'):
        t = np.arange(round(duration*sr))/sr
        if kind=='bass':
            signal = np.sin(math.tau*freq*t)+.25*np.sin(math.tau*freq*2*t)
            env = np.minimum(t/.008,1)*np.exp(-t*7)
        else:
            signal = np.sin(math.tau*freq*t+2*np.exp(-t*12)*np.sin(math.tau*freq*2*t))
            env = np.minimum(t/.004,1)*np.exp(-t*5)
        return signal*env

    def quiet(t):
        return 14.0625<=t<15.9375 or 21.5625<=t<22.5

    roots = [38,34,41,36]
    for step in range(math.ceil(DUR/BEAT*4)):
        at = step*BEAT/4
        if quiet(at):
            continue
        root = roots[int(at/(BEAT*8))%4]
        midi = root+24+[0,7,12,15,12,7,10,7][step%8]
        gain = .055 if at<15.9375 else .075
        if at>=22.5:
            gain *= .65
        add(at,tone(440*2**((midi-69)/12),.6),gain,(-.45,.45)[step%2])
        if step%2==0:
            noise = rng.normal(0,1,3000)
            noise = np.diff(noise,prepend=noise[0])
            add(at,noise*np.exp(-np.arange(3000)/420),.018,.35)
        if step%4==0:
            tt = np.arange(10000)/sr
            kick = np.sin(math.tau*(49*tt+2.5*(1-np.exp(-tt*28))))*np.exp(-tt*22)
            if at>2:
                add(at,kick,.3)
            add(at,tone(440*2**((root-69)/12),.35,'bass'),.15)
        if step%8==4 and at>4.6875:
            tt = np.arange(7000)/sr
            snare = rng.normal(0,1,len(tt))*np.exp(-tt*32)
            add(at,snare,.07,-.15)
    activations = [s[-1] for s in SIGNS]+[15.9375+i*BEAT for i in range(6)]+[18.75]
    for i,at in enumerate(activations):
        tick = rng.normal(0,1,1000)*np.exp(-np.arange(1000)/100)
        add(at,tick,.13)
        add(at,tone(440*2**(([74,77,81,84][i%4]-69)/12),.7),.09)
    time = np.arange(n)/sr
    hum = .003*np.sin(math.tau*100*time)+.001*np.sin(math.tau*200*time)
    rain = rng.normal(0,.0025,n)
    track += (hum+rain)[:,None]
    # Short fades avoid clicks while retaining a held final sign.
    track *= np.minimum(time/.04,1)[:,None]*np.minimum((DUR-time)/.6,1)[:,None]
    track = np.tanh(track)
    with wave.open(str(OUT/'mix.wav'),'wb') as f:
        f.setnchannels(2)
        f.setsampwidth(2)
        f.setframerate(sr)
        f.writeframes((np.clip(track,-1,1)*32767).astype('<i2').tobytes())


def main():
    music()
    command = ['ffmpeg','-hide_banner','-loglevel','error','-y','-f','rawvideo',
               '-pix_fmt','rgb24','-s',f'{W}x{H}','-r',str(FPS),'-i','-',
               '-an','-c:v','libx264','-preset','fast','-crf','18','-pix_fmt','yuv420p',str(OUT/'picture.mp4')]
    with subprocess.Popen(command,stdin=subprocess.PIPE) as process:
        for frame in range(DUR*FPS):
            image = render(frame/FPS)
            if frame==750:
                image.save(ROOT/'poster.jpg',quality=95)
            process.stdin.write(image.tobytes())
            if frame%150==0:
                print(f'Rendered {frame}/{DUR*FPS}',flush=True)
        process.stdin.close()
        if process.wait()!=0:
            raise RuntimeError('Video encoder failed')
    # Two-pass mastering with an explicit duration avoids FFmpeg 6 duration inference.
    result = subprocess.run(['ffmpeg','-hide_banner','-i',str(OUT/'mix.wav'),'-af',
        'loudnorm=I=-14:TP=-1:LRA=9:print_format=json','-f','null','-'],
        capture_output=True,text=True,check=True)
    stats = json.loads(result.stderr[result.stderr.rfind('{'):])
    filt = ('loudnorm=I=-14:TP=-3:LRA=9:linear=false:measured_I='+stats['input_i']+
            ':measured_TP='+stats['input_tp']+':measured_LRA='+stats['input_lra']+
            ':measured_thresh='+stats['input_thresh']+':offset='+stats['target_offset'])
    subprocess.run(['ffmpeg','-hide_banner','-loglevel','error','-y','-i',str(OUT/'picture.mp4'),
        '-i',str(OUT/'mix.wav'),'-map','0:v','-map','1:a','-c:v','copy','-af',filt,
        '-c:a','aac','-b:a','320k','-ar','48000','-t','30','-movflags','+faststart',
        str(ROOT/'entropy-neon-launch.mp4')],check=True)
    (OUT/'mastering.json').write_text(json.dumps(stats,indent=2)+'\n')


if __name__ == '__main__':
    main()
