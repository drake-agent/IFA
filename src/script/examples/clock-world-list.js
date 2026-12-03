// 시계 앱의 세계 시계 목록을 도시와 현재 시각으로 읽어 옵니다
launch('com.apple.mobiletimer');
tap('세계 시계');
waitFor({ label: '세계 시계', role: 'header' });

const list = readList({
  row: { role: 'text', label_regex: ', (오전|오후) ?[0-9]' },
  columns: {
    city: { take: 'label', regex: '^([^,]*)' },
    time: { take: 'label', regex: ', (.*)$' },
  },
  // 읽는 사이에 분이 바뀌어도 같은 줄로 보도록 도시 이름만으로 줄을 가립니다.
  key: 'city',
  max_scrolls: 6,
});
log(`도시 ${list.count}곳을 읽었습니다`);
return { cities: list.rows };
