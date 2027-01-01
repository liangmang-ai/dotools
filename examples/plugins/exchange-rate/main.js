/**
 * DoTools L2 QuickJS isolated plugin example (offline USD/EUR/JPY/HKD -> CNY reference rates).
 * Runs inside `dotools-plugin-worker` with strict 32 MiB memory and 3s execution limits.
 */
function main(input) {
  var raw = (input || "100").trim();
  var amount = parseFloat(raw);
  if (isNaN(amount) || !isFinite(amount)) {
    amount = 100;
  }
  var rates = [
    { code: "USD", label: "美元", cny: 7.22 },
    { code: "EUR", label: "欧元", cny: 7.81 },
    { code: "JPY", label: "日元 (100)", cny: 0.048 },
    { code: "HKD", label: "港币", cny: 0.92 }
  ];
  var lines = [];
  var metadata = [];
  for (var i = 0; i < rates.length; i++) {
    var r = rates[i];
    var converted = (amount * r.cny).toFixed(2);
    lines.push(amount + " " + r.code + " ≈ ¥" + converted + " CNY (" + r.label + ")");
    metadata.push([r.code + " -> CNY", "¥" + converted]);
  }
  return {
    view: "detail",
    title: "离线汇率快速换算 (" + amount + ")",
    body: lines.join("\n"),
    metadata: metadata
  };
}
