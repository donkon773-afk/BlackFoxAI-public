"""Keep offline language assets in atlas builds and their hub copies (stdlib only)."""
from pathlib import Path
import shutil

ATLAS=Path(__file__).resolve().parent

def main():
    runtime=ATLAS.parent/'web/i18n.js'
    for aid in ('neural','cluster','typesafe'):
        directory=ATLAS/aid
        shutil.copy2(runtime,directory/'js/i18n.js')
        for name in ('index.html','index.publish.html'):
            path=directory/name
            text=path.read_text(encoding='utf-8')
            if 'src="js/i18n-en.js"' not in text:
                text='<script src="js/i18n-en.js" defer></script>\n<script src="js/i18n.js" defer></script>\n'+text
                path.write_text(text,encoding='utf-8')

if __name__=='__main__': main()
