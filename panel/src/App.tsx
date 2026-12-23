import { BrowserRouter, Route, Routes } from 'react-router-dom';
import { Layout } from './components/Layout';
import { LivePage } from './pages/LivePage';
import { LoginPage } from './pages/LoginPage';
import { NotFoundPage } from './pages/NotFoundPage';
import { OverviewPage } from './pages/OverviewPage';
import { PlaceholderPage } from './pages/PlaceholderPage';
import { useAuth } from './auth';

export function App(): React.JSX.Element {
  const { status, setAuthenticated } = useAuth();

  if (status === 'loading') {
    return (
      <main id="main">
        <p>Loading…</p>
      </main>
    );
  }

  if (status === 'anonymous') {
    return <LoginPage onSuccess={() => setAuthenticated(true)} />;
  }

  return (
    <BrowserRouter>
      <Routes>
        <Route element={<Layout onLogout={() => setAuthenticated(false)} />}>
          <Route index element={<OverviewPage />} />
          <Route path="live" element={<LivePage />} />
          <Route
            path="calls"
            element={
              <PlaceholderPage
                title="Calls"
                description="Call history, transcripts, and live call actions."
              />
            }
          />
          <Route
            path="providers"
            element={
              <PlaceholderPage
                title="Providers"
                description="Telephony, speech, and brain provider configuration."
              />
            }
          />
          <Route
            path="modes"
            element={<PlaceholderPage title="Modes" description="Call modes and routing rules." />}
          />
          <Route path="*" element={<NotFoundPage />} />
        </Route>
      </Routes>
    </BrowserRouter>
  );
}
