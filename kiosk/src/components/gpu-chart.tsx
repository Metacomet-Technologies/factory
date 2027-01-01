import type { Gpu } from "../api/types";
import { TrendChart } from "./charts/trend-chart";
import { useMarkers } from "../lib/markers";

export default function GpuChart({ history }: { history: Gpu["history"] }) {
  const markers = useMarkers("factory-gpu", "gpu");
  return (
    <TrendChart
      data={history}
      dataKey="utilization_percent"
      label="Utilization (%)"
      ariaLabel="GPU utilization history"
      caption="Utilization · 0–100%"
      markers={markers}
    />
  );
}
