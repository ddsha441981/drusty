import { BrowserRouter, Route, Routes } from 'react-router-dom';
import { Layout } from './components/Layout';
import { BudgetsPage } from './pages/BudgetsPage';
import { CallsPage } from './pages/CallsPage';
import { HealthPage } from './pages/HealthPage';
import { LivePage } from './pages/LivePage';
import { LoginPage } from './pages/LoginPage';
import { ModesPage } from './pages/ModesPage';
import { NotFoundPage } from './pages/NotFoundPage';
import { OverviewPage } from './pages/OverviewPage';
import { ProvidersPage } from './pages/ProvidersPage';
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
          <Route path="calls" element={<CallsPage />} />
          <Route path="providers" element={<ProvidersPage />} />
          <Route path="modes" element={<ModesPage />} />
          <Route path="budgets" element={<BudgetsPage />} />
          <Route path="health" element={<HealthPage />} />
          <Route path="*" element={<NotFoundPage />} />
        </Route>
      </Routes>
    </BrowserRouter>
  );
}
