// Deterministic offline temperature converter for DoTools L2 QuickJS worker.
// Pure synchronous `main(input: string) => ViewSpec`, zero network or host I/O.
function main(input) {
  var raw = String(input == null ? "" : input).trim();
  if (!raw) {
    return {
      view: "detail",
      title: "温度单位换算 (C / F / K)",
      body: "请输入不低于 -273.15 °C 的十进制摄氏度数值，例如 25 或 -40",
      metadata: [
        ["示例", "temp 25 -> 77.00 °F / 298.15 K"],
        ["冰点", "0 °C = 32.00 °F = 273.15 K"]
      ]
    };
  }
  var decimal = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$/.test(raw);
  var celsius = decimal ? Number(raw) : NaN;
  var fahrenheit = (celsius * 9) / 5 + 32;
  if (!Number.isFinite(fahrenheit) || celsius < -273.15) {
    return {
      view: "detail",
      title: "输入格式无效",
      body: "请输入不低于 -273.15 °C 且可换算的有限十进制数字，如 25 或 -10.5。",
      metadata: []
    };
  }
  var kelvin = celsius + 273.15;
  return {
    view: "detail",
    title: "温度换算结果",
    body: celsius.toFixed(2) + " °C = " + fahrenheit.toFixed(2) + " °F = " + kelvin.toFixed(2) + " K",
    metadata: [
      ["Celsius (°C)", celsius.toFixed(2) + " °C"],
      ["Fahrenheit (°F)", fahrenheit.toFixed(2) + " °F"],
      ["Kelvin (K)", kelvin.toFixed(2) + " K"]
    ]
  };
}
