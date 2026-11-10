"""Bounded local-model probes; no desktop input or production writes."""
import argparse
import base64
import io
import json
import time
import urllib.request
from pathlib import Path


def run(node, label, extra, image_width=0, fast=False):
    question = 'Return exactly {"answer":42}. Do not explain.'
    content = question
    if image_width:
        from PIL import Image, ImageDraw, ImageFont
        im = Image.new('RGB', (1920, 1080), '#dde4ec')
        draw = ImageDraw.Draw(im)
        font = ImageFont.truetype('C:/Windows/Fonts/arial.ttf', 48)
        draw.rectangle((40, 40, 1880, 90), fill='#26364b')
        draw.text((60, 110), 'Desktop test', fill='black', font=font)
        for box, text in [((100, 250, 400, 400), 'Vim'), ((650, 250, 1050, 400), 'Settings'), ((1300, 250, 1750, 400), 'Browser')]:
            draw.rectangle(box, fill='white', outline='black', width=3)
            draw.text((box[0]+40, box[1]+50), text, fill='black', font=font)
        if image_width != 1920:
            im = im.resize((image_width, round(1080*image_width/1920)))
        buf=io.BytesIO(); im.save(buf, format='PNG')
        url='data:image/png;base64,'+base64.b64encode(buf.getvalue()).decode()
        content=[{'type':'image_url','image_url':{'url':url}}, {'type':'text','text':'What is the label of the leftmost white button? Return only the label, no explanation.'}]
    messages=[{'role':'user','content':content}]
    if fast:
        messages.insert(0, {'role':'system','content':'[BLACKFOX_GUI_FAST_V1]\nReturn only the requested result.'})
    payload={'model':node['model'],'messages':messages, 'temperature':0, 'max_tokens':128,'stream':True,'stream_options':{'include_usage':True},**extra}
    started=time.perf_counter(); first=None; final=''; reasoning=''; usage={}; finish=None
    try:
        req=urllib.request.Request(node['endpoint'],data=json.dumps(payload).encode(),headers={'Content-Type':'application/json'})
        with urllib.request.urlopen(req,timeout=100) as resp:
            for raw in resp:
                line=raw.decode().strip()
                if not line.startswith('data:'): continue
                data=line[5:].strip()
                if data=='[DONE]': break
                event=json.loads(data)
                if event.get('usage'): usage=event['usage']
                for choice in event.get('choices',[]):
                    delta=choice.get('delta',{})
                    c=delta.get('content') or ''; r=delta.get('reasoning_content') or delta.get('reasoning') or ''
                    if (c or r) and first is None: first=round((time.perf_counter()-started)*1000)
                    final+=c; reasoning+=r
                    finish=choice.get('finish_reason') or finish
        result={'case':label,'width':image_width,'ms':round((time.perf_counter()-started)*1000),'first_ms':first,'content':final,'reasoning_chars':len(reasoning),'usage':usage,'finish':finish}
    except Exception as exc:
        result={'case':label,'ms':round((time.perf_counter()-started)*1000),'error_type':type(exc).__name__}
    print(json.dumps(result,ensure_ascii=False),flush=True)
    return result


if __name__=='__main__':
    ap=argparse.ArgumentParser(); ap.add_argument('--config',required=True); ap.add_argument('--image',action='store_true'); ap.add_argument('--fast',action='store_true'); args=ap.parse_args()
    node=json.loads(Path(args.config).read_text(encoding='utf-8'))['nodes']['macbook']
    if args.image:
        for width in [1920,1280,960]: run(node,'image-gui-fast' if args.fast else 'image-template-off',{'reasoning_effort':'none','chat_template_kwargs':{'enable_thinking':False}},width,fast=args.fast)
    elif args.fast:
        run(node,'gui-fast',{'reasoning_effort':'none'},fast=True)
    else:
        run(node,'current-none',{'reasoning_effort':'none'})
        run(node,'template-off',{'reasoning_effort':'none','chat_template_kwargs':{'enable_thinking':False}})
