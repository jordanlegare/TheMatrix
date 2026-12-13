const shapes={
  play:'<path fill="currentColor" d="M6 4.8v14.4a.8.8 0 0 0 1.2.7l12-7.2a.8.8 0 0 0 0-1.4l-12-7.2a.8.8 0 0 0-1.2.7z"/>',
  save:'<path d="M12 3v12m-5-5 5 5 5-5M4 15v5h16v-5"/>',
  sliders:'<path d="M3 6h4m4 0h10M3 12h10m4 0h4M3 18h5m4 0h9"/><circle cx="9" cy="6" r="2"/><circle cx="15" cy="12" r="2"/><circle cx="10" cy="18" r="2"/>',
  reset:'<path d="M3 11a9 9 0 1 1 2.5 7M3 4v7h7"/>',
  book:'<path d="M12 6C8 3 4 4 2 4.5v15C6 18.5 9 19 12 21c3-2 6-2.5 10-1.5v-15C19 4 15 3 12 6v15"/>',
  terminal:'<path d="m4 5 6 6-6 6m9 1h8"/>',
  code:'<rect x="2" y="3" width="20" height="18" rx="3"/><path d="m6 9 3 3-3 3m6 0h5"/>',
  compare:'<rect x="2.5" y="4" width="7" height="16" rx="1.6"/><rect x="14.5" y="4" width="7" height="16" rx="1.6"/>',
  flask:'<path d="M9 3h6m-5 0v6L4 19a1.5 1.5 0 0 0 1.5 2h13a1.5 1.5 0 0 0 1.5-2L14 9V3M7.5 13h9"/>',
  moon:'<path d="M20.5 14.5A9 9 0 0 1 9.5 3.5a9 9 0 1 0 11 11z"/>',
  down:'<path d="m6 9 6 6 6-6"/>',
  zoom:'<circle cx="10.5" cy="10.5" r="6.7"/><path d="m16 16 5 5"/>',
  expand:'<path d="M8.5 4H4v4.5m11.5-4.5H20v4.5M4 15.5V20h4.5M20 15.5V20h-4.5"/>',
  focus:'<circle cx="12" cy="12" r="7.5"/><path d="M12 2v4m0 12v4M2 12h4m12 0h4"/><circle cx="12" cy="12" r="1.5"/>',
  plus:'<path d="M5 12h14M12 5v14"/>',minus:'<path d="M5 12h14"/>',
  close:'<path d="m6 6 12 12M6 18 18 6"/>',
  relay:'<circle cx="12" cy="12" r="2"/><path d="M7.8 7.8a6 6 0 0 0 0 8.4m8.4 0a6 6 0 0 0 0-8.4M5 5a10 10 0 0 0 0 14m14 0a10 10 0 0 0 0-14"/>',
  sockets:'<rect x="3" y="3" width="18" height="7.5" rx="2"/><rect x="3" y="13.5" width="18" height="7.5" rx="2"/><path d="M7 6.7h.4M7 17.2h.4"/>',
  band:'<path d="M2 13h5l3-9 4 16 3-10 2 3h3"/>',
  ram:'<rect x="5" y="5" width="14" height="14" rx="2"/><path d="M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3M9 9h6v6H9z"/>',
  clock:'<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  gauge:'<path d="M3.5 19a10 10 0 1 1 17 0h-17zM12 14l4-5"/><circle cx="12" cy="14" r="1"/>',
  copy:'<rect x="9" y="9" width="12" height="12" rx="2"/><path d="M14 6V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h1"/>',
  check:'<path d="m4 13 5 5L20 6"/>',
  hand:'<path d="m8 12-1-7a1.6 1.6 0 0 1 3.2-.4L11 10l-.2-7a1.6 1.6 0 0 1 3.2 0v7l.4-5a1.6 1.6 0 0 1 3.2.3l-.2 6 .8-3a1.5 1.5 0 1 1 3 .6l-1.3 8.2A6 6 0 0 1 14 22h-2c-3 0-4.5-2-6-4l-3.2-4a1.8 1.8 0 0 1 2.6-2.5L8 14z"/>',
  info:'<circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-9v.3"/>',
  chart:'<path d="M3 3v17h18M7 14l4-5 4 3 6-7"/>',
  nodes:'<circle cx="5" cy="17" r="3"/><circle cx="12" cy="5" r="3"/><circle cx="19" cy="17" r="3"/><path d="m6.5 14.4 4-6.7m3 0 4 6.7M8 17h8"/>'
};
export function icon(name,size=18){
  return '<svg aria-hidden="true" width="'+size+'" height="'+size+'" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round">'+shapes[name]+'</svg>';
}
