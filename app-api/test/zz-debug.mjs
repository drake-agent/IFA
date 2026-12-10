import { execFileSync } from 'node:child_process';
import { buildSomMarks } from '../lib/som.mjs';
import { renderSomImage } from '../lib/som-render.mjs';
const reading = { screen: { width: 390, height: 844 }, apps: [{ pid: 1, name: '토스' }], elements: [
  { id: 'h1', role: 'header', label: '토스뱅크', frame: { x: 20, y: 60, w: 160, h: 36 } },
  { id: 'c1', role: 'cell', label: '이번 달 소비 내역', frame: { x: 20, y: 150, w: 240, h: 52 } },
  { id: 'b1', role: 'button', label: '송금', frame: { x: 290, y: 156, w: 80, h: 40 } },
  { id: 's1', role: 'search_field', label: 'Search Coupang', frame: { x: 20, y: 250, w: 350, h: 44 } } ] };
const obs = buildSomMarks({ reading });
const r = await renderSomImage({ inputPng: null, outputPng: '/tmp/w.png', screen: obs.screen, marks: obs.marks, wireframe: true });
console.log(JSON.stringify(r));
for (const lang of ['eng', 'kor+eng']) for (const psm of ['11', '3']) {
  const out = execFileSync('tesseract', ['/tmp/w.png', 'stdout', '-l', lang, '--psm', psm, 'tsv'], { encoding: 'utf8' });
  console.log('==', lang, psm); console.log(out.split('\n').filter((l) => l.startsWith('5\t')).map((l) => l.split('\t').slice(10).join(' ')).join('\n'));
}
