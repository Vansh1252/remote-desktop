import { inApp } from '../../lib/api';
import { fmtId } from '../remote-session/rtc';
import { fmtDuration, fmtWhen, type HistoryEntry } from '../../lib/utils';
import { ConfirmButton, Icon } from '../../components/ui';

export default function History({ history, clear, ongoing, openDevice }: {
  history: HistoryEntry[]; clear: () => void; ongoing?: string; openDevice: (address: string, name?: string) => void;
}) {
  return (
    <div className="page">
      <header className="page-head">
        <h1>History</h1>
        <p className="muted">{inApp ? 'Sessions you started, and sessions where someone connected to this PC.' : 'Sessions you started.'}</p>
        {history.length > 0 && <div className="page-actions"><ConfirmButton label="Clear history" confirm="Click again to clear" onConfirm={clear} /></div>}
      </header>
      <section className="card">
        {history.length === 0 ? <p className="muted empty">No sessions yet.</p> : (
          <table className="table">
            <thead>
              <tr><th scope="col">Direction</th><th scope="col">Device</th><th scope="col">Started</th><th scope="col" className="num">Duration</th><th scope="col"><span className="sr-only">Actions</span></th></tr>
            </thead>
            <tbody>
              {history.map(h => (
                <tr key={h.id}>
                  <td>
                    <span className={`dir dir-${h.dir}`}><Icon name={h.dir} size={15} />{h.dir === 'in' ? 'Incoming' : 'Outgoing'}</span>
                  </td>
                  <td><strong>{h.name}</strong>{h.name !== fmtId(h.address) && <span className="muted addr"> {fmtId(h.address)}</span>}</td>
                  <td>{fmtWhen(h.start)}</td>
                  <td className="num">{h.end ? fmtDuration(h.end - h.start) : <span className="muted">{h.id === ongoing ? 'In progress' : 'Not recorded'}</span>}</td>
                  <td className="num">{h.dir === 'out' && (
                    <button className="btn btn-sm" onClick={() => openDevice(h.address, h.name !== fmtId(h.address) ? h.name : undefined)}>Connect</button>
                  )}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
