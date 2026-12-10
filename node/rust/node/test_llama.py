"""With Llama-3.2-1B offered next to SmolLM2: does a question that had no model now get one,
and does Llama give the same words whole and shared between several peers?"""
import re, subprocess, sys, shutil
src = open('test_lookup.py').read()
exec(src.split('shutil.rmtree(RUN')[0])
RUN.mkdir(parents=True, exist_ok=True)
LLAMA, S = 'llama-3.2-1b-instruct-q8_0', str(D / 'select')
with Net([(3000, 'models-llama')]) as net:
    whole = net.ask(models=LLAMA, n=40)
    print('whole :', whole['route'], f"{whole['wall']:.2f} s", re.findall('^TIMING (.*)$', whole['out'], re.M))
with Net([(520, 'models-llama')] * 4) as net:
    split = net.ask(models=LLAMA, n=40)
    check('Llama shared between four peers', split['ok'] and len(split['route']) >= 3, split['out'])
    check('same words as whole', split['tokens'] == whole['tokens'], (split['tokens'], whole['tokens']))
    print('split :', split['route'], f"{split['wall']:.2f} s", re.findall('^TIMING (.*)$', split['out'], re.M))
    again = net.ask(models=LLAMA, n=40)
    print('again :', f"{again['wall']:.2f} s, nothing loaded: {not again['loaded']}")
print('failed:', failed or 'none')
