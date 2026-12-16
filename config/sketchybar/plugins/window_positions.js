// Print "<window-id> <x> <y>" for each window id given as an argument.
// AeroSpace window ids are CGWindowIDs, and CGWindowListCopyWindowInfo
// returns window bounds without any extra permission. Used by
// aerospace_icons.sh to order a workspace's icons left -> right, since
// `aerospace list-windows` only sorts by app name.
ObjC.import('CoreGraphics');
function run(argv) {
  const want = new Set(argv.map(Number));
  const info = ObjC.castRefToObject(
    $.CGWindowListCopyWindowInfo($.kCGWindowListOptionAll, 0));
  const out = [];
  for (let i = 0; i < info.count; i++) {
    const w = info.objectAtIndex(i);
    const id = w.objectForKey('kCGWindowNumber').js;
    if (!want.has(id)) continue;
    const b = w.objectForKey('kCGWindowBounds');
    out.push(id + ' ' + b.objectForKey('X').js + ' ' + b.objectForKey('Y').js);
  }
  return out.join('\n');
}
