const KST = 'Asia/Seoul';
const routeDate = new Intl.DateTimeFormat('ko-KR', {
  timeZone: KST,
  dateStyle: 'short',
  timeStyle: 'short',
});
const eventTime = new Intl.DateTimeFormat('ko-KR', {
  timeZone: KST,
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  fractionalSecondDigits: 3,
  hour12: false,
});
const directions = {
  left: '왼쪽',
  right: '오른쪽',
  straight: '직진 방향',
  uturn: '유턴',
  toll: '요금소',
  arrive: '도착',
  unknown: '방향 미확인',
};
const routeStates = { 0: '미활성', 1: '활성', 2: '알 수 없음', 3: '해당 없음' };
const transportRoles = {
  profile: '프로파일',
  segment: '도로 구간',
  shortProfile: '단거리 프로파일',
  ramp: '진출입로',
  stub: '분기',
  roadInfo: '도로 정보',
  warning: '주의 정보',
  camera: '카메라 정보',
  position: '위치',
  tbt: '턴 안내',
  observed: '관측',
};
const MAX_SEGMENTS = 4;

const form = document.querySelector('#log-form');
const route = document.querySelector('#route');
const start = document.querySelector('#start');
const count = document.querySelector('#count');
const analyze = document.querySelector('#analyze');
const download = document.querySelector('#download');
const resultPanel = document.querySelector('#results');
const status = document.querySelector('#status');

let segmentNumbers = new Set();
let activeRequest;
let latestReport;

function node(tag, text = '', className = '') {
  const element = document.createElement(tag);
  element.textContent = text;
  element.className = className;
  return element;
}

function updateStatus(text, tone = '') {
  status.textContent = text;
  status.dataset.tone = tone;
}

function replaceOptions(select, rows) {
  select.replaceChildren(...rows.map(([value, text]) => {
    const option = node('option', text);
    option.value = value;
    return option;
  }));
}

function resetResults() {
  latestReport = undefined;
  resultPanel.hidden = true;
  download.disabled = true;
}

function canAnalyze() {
  return Boolean(route.value && start.value && count.value);
}

function nextRequest() {
  activeRequest?.abort();
  activeRequest = new AbortController();
  return activeRequest;
}

async function requestJson(path, signal, useServerError = false) {
  const response = await fetch(path, { cache: 'no-store', signal });
  const payload = await response.json().catch(() => null);
  if (!response.ok || payload?.ok !== true) {
    if (useServerError && typeof payload?.error === 'string') {
      const error = new Error('analysis failed');
      error.publicMessage = payload.error;
      throw error;
    }
    throw new Error('request failed');
  }
  return payload;
}

function setCounts() {
  const previous = Number(count.value);
  const first = Number(start.value);
  const lengths = [];
  for (let n = 1; n <= MAX_SEGMENTS && segmentNumbers.has(first + n - 1); n += 1) {
    lengths.push([n, `${n}개`]);
  }
  replaceOptions(count, lengths);
  if (lengths.length) count.value = String(Math.min(previous || MAX_SEGMENTS, lengths.length));
  count.disabled = !lengths.length;
  analyze.disabled = !canAnalyze();
}

async function loadSegments() {
  const request = nextRequest();
  const selectedRoute = route.value;
  resetResults();
  start.disabled = count.disabled = analyze.disabled = true;
  segmentNumbers = new Set();
  replaceOptions(start, []);
  replaceOptions(count, []);
  updateStatus('주행 구간을 불러오는 중입니다.');
  try {
    const payload = await requestJson(
      `/api/dashcam/segments/${encodeURIComponent(selectedRoute)}?limit=2000`,
      request.signal,
    );
    if (activeRequest !== request) return;
    const indexes = Array.isArray(payload.segments)
      ? payload.segments
        .map((segment) => String(segment).match(/--(\d+)$/)?.[1])
        .filter((value) => value !== undefined)
        .map(Number)
        .filter(Number.isSafeInteger)
        .sort((a, b) => a - b)
      : [];
    segmentNumbers = new Set(indexes);
    replaceOptions(start, Array.from(segmentNumbers, (value) => [value, `구간 ${value}`]));
    start.disabled = !indexes.length;
    setCounts();
    updateStatus(indexes.length
      ? '주차 후 시동을 끈 상태에서 시작 구간과 구간 수를 고르고 분석을 누르세요.'
      : '분석할 수 있는 주행 구간이 없습니다.');
  } catch {
    if (activeRequest === request) updateStatus('주행 구간을 불러오지 못했습니다.', 'attention');
  }
}

async function loadRoutes() {
  try {
    const payload = await requestJson('/api/dashcam/routes?limit=20&segment_limit=1');
    const entries = Array.isArray(payload.routes) ? payload.routes : [];
    const options = entries.filter((entry) => typeof entry.route === 'string').map((entry) => {
      const epoch = entry.routeStartEpoch;
      const label = Number.isFinite(epoch) && epoch > 0
        ? routeDate.format(epoch * 1000)
        : '시각 미기록';
      return [entry.route, `${label} · ${entry.route}`];
    });
    if (!options.length) {
      updateStatus('저장된 주행이 없습니다.');
      return;
    }
    replaceOptions(route, options);
    route.disabled = false;
    await loadSegments();
  } catch {
    updateStatus('저장된 주행을 불러오지 못했습니다. 페이지를 새로고침해 주세요.', 'attention');
  }
}

function clockLabel(kst) {
  const timestamp = typeof kst === 'string' ? Date.parse(kst) : NaN;
  return Number.isFinite(timestamp) ? eventTime.format(timestamp) : '';
}

function numberLabel(value, digits = 0) {
  return Number.isFinite(value) ? value.toFixed(digits) : '';
}

function relativeLabel(seconds) {
  const label = numberLabel(seconds, 3);
  return label ? `+${label}초` : '';
}

function eventCell(event) {
  const absolute = clockLabel(event.kst);
  const relative = relativeLabel(event.seconds);
  const cell = node('td', absolute || relative || '시각 미기록');
  if (absolute && relative) cell.append(node('span', relative, 'detail'));
  return cell;
}

function directionLabel(record) {
  const angle = numberLabel(record.angleDeg, 1);
  const direction = directions[record.direction] || '방향 미확인';
  if (!angle) return direction;
  return `${direction} ${record.angleDeg > 0 ? '+' : ''}${angle}°`;
}

function distanceLabel(value) {
  const distance = numberLabel(value);
  return distance ? `${distance} m` : '거리 미기록';
}

function ev4Row(event) {
  const row = node('tr');
  const cue = (direction, distance) => {
    const cell = node('td', directions[direction] || '안내 미기록');
    if (Number.isFinite(distance)) cell.append(node('span', distanceLabel(distance), 'detail'));
    return cell;
  };
  row.append(eventCell(event), cue(event.direction, event.distanceM),
    cue(event.nextDirection, event.nextDistanceM), node('td', numberLabel(event.displayType) || '미기록'));
  return row;
}

function appendRawBranchFields(element, record) {
  const fields = [];
  if (Number.isFinite(record.laneFowRaw)) fields.push(`차로·도로 형식 원시값 ${record.laneFowRaw}`);
  if (Number.isFinite(record.branchAttr)) fields.push(`분기 속성 원시값 ${record.branchAttr}`);
  if (fields.length) element.append(node('span', fields.join(' · '), 'detail'));
}

function candidateRow(record) {
  const row = node('tr');
  const main = node('td', directionLabel(record));
  main.append(node('span', `수신 당시 ${distanceLabel(record.offsetM)}`, 'detail'));
  const estimate = relativeLabel(record.estimatedSeconds);
  if (estimate) main.append(node('span', `지점 도달 추정 ${estimate}`, 'detail'));
  appendRawBranchFields(main, record);
  const optionCell = node('td');
  if (record.alternatives?.length) {
    const options = node('ul');
    for (const option of record.alternatives) {
      const item = node('li', `${option.marker} · ${directionLabel(option)}`);
      const details = [`수신 당시 ${distanceLabel(option.offsetM)}`];
      if (option.path9Match) details.push('0x4C1 경로 9 동반');
      item.append(node('span', details.join(' · '), 'detail'));
      appendRawBranchFields(item, option);
      options.append(item);
    }
    optionCell.append(options);
  } else {
    optionCell.textContent = '동반 후보 미관측';
  }
  const routeState = routeStates[record.routeState] || '상태 미기록';
  const routeCell = node('td', routeState);
  if (Number.isFinite(record.routeBit)) routeCell.append(node('span', `169 경로 비트 ${record.routeBit}`, 'detail'));
  row.append(eventCell(record), main, optionCell, routeCell);
  return row;
}

function laneRow(event) {
  const row = node('tr');
  const cell = node('td');
  cell.append(node('code', String(event.code)));
  row.append(eventCell(event), cell);
  return row;
}

function otherRow(event) {
  const row = node('tr');
  const kind = Number.isFinite(event.bus)
    ? `0x09A · ${event.marker}`
    : event.marker ? `${event.marker} · 위치 미연결` : '0x4C1 · 경로 9';
  const value = event.marker ? directionLabel(event) : routeStates[event.state] || '상태 미기록';
  const record = node('td', value);
  appendRawBranchFields(record, event);
  row.append(eventCell(event), node('td', kind), record, node('td', distanceLabel(event.offsetM)));
  return row;
}

function transportRow(event) {
  const row = node('tr');
  const values = [event.address, event.bus, event.dlc, event.count, transportRoles[event.role] || '관측'];
  row.append(...values.map((value) => node('td', value)));
  return row;
}

function renderTable(name, rows, total) {
  const count = Number.isFinite(total) && total > rows.length ? `${rows.length} / ${total}` : rows.length;
  document.querySelector(`#${name}-count`).textContent = `${count}건`;
  document.querySelector(`#${name}-region`).hidden = !rows.length;
  document.querySelector(`#no-${name}`).hidden = Boolean(rows.length);
}

function renderReport(payload, selectedStart, selectedCount) {
  const result = payload.result;
  const candidates = result.candidates || [];
  const laneChanges = result.laneChanges || [];
  const ev4 = result.ev4Tbt || [];
  const transport = result.transport || [];
  const otherRecords = [
    ...(result.unpairedAlternatives || []), ...(result.contexts || []), ...(result.wrappedStubs || []),
  ];
  otherRecords.sort((a, b) => a.seconds - b.seconds);
  const scope = document.querySelector('#scope');
  const coverage = document.querySelector('#coverage');
  const last = selectedStart + selectedCount - 1;
  const range = last === selectedStart ? `구간 ${selectedStart}` : `구간 ${selectedStart}–${last}`;
  const duration = numberLabel(result.durationSeconds);
  scope.textContent = [payload.route, range, duration && `${duration}초`, '한국시간'].filter(Boolean).join(' · ');
  const notices = [];
  if (!result.supported) notices.push('K8 분기 신호 해석은 차량 형식이 확인된 로그에 표시됩니다.');
  if (result.truncated) notices.push('분석 한도에 도달해 표시 범위가 일부로 제한되었습니다.');
  coverage.textContent = notices.join(' ');
  coverage.hidden = !notices.length;
  coverage.dataset.tone = 'attention';
  document.querySelector('#candidates').replaceChildren(...candidates.map(candidateRow));
  document.querySelector('#lane-changes').replaceChildren(...laneChanges.map(laneRow));
  document.querySelector('#ev4-rows').replaceChildren(...ev4.map(ev4Row));
  document.querySelector('#other-rows').replaceChildren(...otherRecords.map(otherRow));
  document.querySelector('#other-count').textContent = `${otherRecords.length}건`;
  document.querySelector('#transport-rows').replaceChildren(...transport.map(transportRow));
  const transportDetails = document.querySelector('#transport-records');
  transportDetails.open = false;
  transportDetails.hidden = !transport.length;
  const details = document.querySelector('#other-records');
  details.open = false;
  details.hidden = !otherRecords.length;
  renderTable('ev4', ev4, result.counts?.ev4Tbt);
  renderTable('candidate', candidates, result.counts?.candidates);
  renderTable('lane', laneChanges, result.counts?.laneChanges);
  latestReport = payload;
  download.disabled = !(ev4.length || candidates.length || laneChanges.length
    || otherRecords.length || transport.length || result.routeStates?.length);
  resultPanel.hidden = false;
}

function changeRange() {
  activeRequest?.abort();
  resetResults();
  setCounts();
  updateStatus('선택한 범위를 분석하려면 분석을 누르세요.');
}

async function performAnalysis(event) {
  event.preventDefault();
  if (analyze.disabled || !canAnalyze()) return;
  const request = nextRequest();
  const selectedStart = Number(start.value);
  const selectedCount = Number(count.value);
  const query = new URLSearchParams({ route: route.value, start: selectedStart, count: selectedCount });
  resetResults();
  analyze.disabled = true;
  updateStatus('저장된 주행 로그를 분석하는 중입니다.');
  try {
    const payload = await requestJson(`/api/stock-nav-probe?${query}`, request.signal, true);
    if (activeRequest !== request) return;
    renderReport(payload, selectedStart, selectedCount);
    updateStatus('분석을 마쳤습니다.');
  } catch (error) {
    if (activeRequest !== request || request.signal.aborted) return;
    updateStatus(error.publicMessage || '선택한 로그를 분석하지 못했습니다. 다시 시도해 주세요.', 'attention');
  } finally {
    if (activeRequest === request) analyze.disabled = !canAnalyze();
  }
}

function csvField(value) {
  const text = String(value ?? '');
  const safe = typeof value === 'string' && /^[\s]*[=+\-@]/.test(text) ? `'${text}` : text;
  return `"${safe.replaceAll('"', '""')}"`;
}

function downloadCsv() {
  if (!latestReport) return;
  const columns = [
    ['kind', '종류'],
    ['kst', '수신 시각(KST)'],
    ['seconds', '선택 범위 시작 후 초'],
    ['marker', '후보 번호'],
    ['direction', '방향'],
    ['angleDeg', '각도(도)'],
    ['distanceM', '수신 당시 거리(m)'],
    ['estimatedSeconds', '지점 도달 추정(초)'],
    ['routeBit', '계산 경로 비트'],
    ['routeState', '계산 경로 상태'],
    ['code', '0x4B4 원시 코드'],
    ['path9Match', '0x4C1 경로 9 동반'],
    ['residualM', '동반 후보 위치 차이(m)'],
    ['groupSeconds', '그룹 기준 초'],
    ['laneFowRaw', '차로·도로 형식 원시값'],
    ['branchAttr', '분기 속성 원시값'],
    ['nextDirection', '다음 안내 방향'],
    ['nextDistanceM', '다음 안내 거리(m)'],
    ['displayType', 'EV4 표시 유형'],
    ['address', 'CAN ID'],
    ['bus', '버스'],
    ['dlc', '길이(바이트)'],
    ['count', '수신 건수'],
  ];
  const rows = [];
  const result = latestReport.result;
  const append = (kind, event, groupSeconds) => rows.push({
    ...event,
    kind,
    direction: directions[event.direction],
    nextDirection: directions[event.nextDirection],
    routeState: event.routeState ?? event.state,
    distanceM: event.distanceM ?? event.offsetM,
    path9Match: event.path9Match ? 1 : '',
    groupSeconds,
  });
  for (const event of result.ev4Tbt || []) {
    append('EV4 직접 안내', event);
  }
  for (const event of result.candidates || []) {
    append('K8 분기 후보 추정', event);
    for (const option of event.alternatives || []) {
      append('K8 동반 후보 추정', option, event.seconds);
    }
  }
  for (const event of result.laneChanges || []) {
    append('0x4B4 코드', event);
  }
  for (const event of result.routeStates || []) {
    append('0x4B9 상태', event);
  }
  for (const event of result.contexts || []) {
    append('0x4C1 경로 9', event);
  }
  for (const event of result.unpairedAlternatives || []) {
    append('위치 미연결 후보', event);
  }
  for (const event of result.wrappedStubs || []) {
    append('EV4 0x09A 분기 형식', { ...event, address: '0x09A' });
  }
  for (const event of result.transport || []) {
    append('CAN 수신 건수', event);
  }
  const header = columns.map(([, label]) => csvField(label)).join(',');
  const text = [header, ...rows.map((row) => columns.map(([key]) => csvField(row[key])).join(','))].join('\r\n');
  const blob = new Blob(['\uFEFF', text], { type: 'text/csv;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const link = node('a');
  const routeName = latestReport.route.replace(/[^a-zA-Z0-9_-]/g, '_');
  const range = (latestReport.segments || []).filter(Number.isSafeInteger).join('-');
  link.download = `stock-nav-${routeName}${range ? `-${range}` : ''}.csv`;
  link.href = url;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

route.addEventListener('change', loadSegments);
start.addEventListener('change', changeRange);
count.addEventListener('change', changeRange);
form.addEventListener('submit', performAnalysis);
download.addEventListener('click', downloadCsv);
loadRoutes();
