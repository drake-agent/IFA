// 설정 앱을 새로 열어 일반 › 정보에서 iOS 버전을 읽어 옵니다
launch('com.apple.Preferences', { restart: true });
scroll('down', { until: '일반' });
tap('일반');
tap('정보');
const version = readField({ selector: 'iOS 버전', take: 'value' });
log('iOS 버전:', version);
return { ios_version: version };
