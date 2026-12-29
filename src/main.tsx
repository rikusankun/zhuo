import ReactDOM from "react-dom/client";
import "./index.css";
import App from "./App";
import ErrorBoundary from "./components/ErrorBoundary";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <ErrorBoundary fallback={<CrashScreen />}>
    <App />
  </ErrorBoundary>
);

function CrashScreen() {
  return (
    <div className="crash-screen">
      <h1>界面出错了</h1>
      <p>聊天记录和记忆都在本地盘上，没有丢。刷新页面即可恢复。</p>
      <button className="primary" onClick={() => window.location.reload()}>
        刷新页面
      </button>
    </div>
  );
}
