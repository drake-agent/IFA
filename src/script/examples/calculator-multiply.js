// 계산기 앱으로 두 수를 곱합니다 (args.a, args.b; 기본값 12와 34)
const a = String(args.a ?? 12);
const b = String(args.b ?? 34);
for (const n of [a, b]) {
  if (!/^[0-9]+$/.test(n)) {
    throw new Error(`a와 b에는 숫자만 넣을 수 있습니다 (받은 값: ${n})`);
  }
}

launch('com.apple.calculator');
waitFor('등호');

// 지우기 키는 입력이 있으면 "지우기", 없으면 "모두 지우기"라서 두 번 누릅니다.
const clearKey = { label_regex: '^(모두 )?지우기$' };
tap([clearKey, clearKey, ...a.split(''), '곱하기', ...b.split(''), '등호']);

// 결과 숫자는 레이블이 없고 식별자 "StandardInputView;value:<n>" 안에 있습니다.
const result = readField({
  selector: { id_contains: 'StandardInputView' },
  take: 'identifier',
  regex: 'value:(.*)$',
});
return { result };
