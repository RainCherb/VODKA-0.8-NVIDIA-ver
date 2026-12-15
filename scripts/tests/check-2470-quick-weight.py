"""Regression #2470: compare the production quick-weight visitor to 0.7.6.

Run from repository root with Python 3 and rustc >=1.85. Tests minimal host
stand-ins, not live D3D12 or Wine. The synthetic cfg switches only select
the compiled gate. Trace each visited host and count allocator calls during
the scan, never the setup or printing. No external files or network required.
"""
from pathlib import Path
import tempfile,subprocess
root=Path("crates/larp-gpu/src")
def span(p,a,b):
 s=p.read_text()
 i=s.index(a)
 return s[i:s.index(b,i)]
old=r'''fn old_weight(lists: &[This], threshold: u64) -> u64 {
    use super::Step;
    let mut total = 0u64;
    for &l in lists {
        for h in crate::list::host_lists_of(l) {
            let d = h.deferred();
            total += 1 + d.copies.len() as u64;
            if total >= threshold {
                return total;
            }
            for step in &d.copies {
                match step {
                    &Step::Copy(_, _, len, _) | &Step::Fill(_, _, len, _) => {
                        total += (len >> 16) as u64;
                        if total >= threshold {
                            return total;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    total
}

'''
new=span(root/'host/sendprep.rs','fn quick_weight(', '/// Plans the cuts').replace('cfg!(windows)', 'cfg!(test_native)')
ls=span(root/'list.rs',"pub(crate) fn host_lists_of", '/// Whether submission of this title list')
src=r'''
use std::alloc::{System,Layout,GlobalAlloc};
use std::sync::atomic::{AtomicUsize,AtomicBool, Ordering::Relaxed};
static TRACE:AtomicUsize=AtomicUsize::new(0);
static N:AtomicUsize=AtomicUsize::new(0);
struct Count;
unsafe impl GlobalAlloc for Count {
  unsafe fn alloc(&self,l:Layout)->*mut u8 {N.fetch_add(1,Relaxed);unsafe{System.alloc(l)}}
  unsafe fn dealloc(&self,p:*mut u8,l:Layout){unsafe{System.dealloc(p,l)}}
}
#[global_allocator] static ALLOC:Count=Count;
static NVIDIA:AtomicBool=AtomicBool::new(false);
static WINE:AtomicBool=AtomicBool::new(false);
mod larp_shader {pub mod emit { pub fn host_nvidia()->bool {crate::NVIDIA.load(crate::Relaxed)}}}
type This=*const ();
mod host{
    pub fn on_wine()->bool{crate::WINE.load(crate::Relaxed)}
    pub enum Step{Copy((),(),usize,()),Fill((),(),usize,()),Other}
    pub struct HostList{pub copies:Vec<Step>}
    impl HostList {pub fn deferred(&self)->&Self{
        let v=crate::TRACE.load(crate::Relaxed);
        crate::TRACE.store(v.rotate_left(5) ^ self as *const _ as usize,crate::Relaxed);
        self
    }}
    pub mod sendprep {
        use crate::{This,larp_shader};
''' + old + new + r'''
        pub fn run(lists:&[This], threshold:u64, old:bool)->u64 {
            if old{old_weight(lists,threshold)}else{quick_weight(lists,threshold)}
        }
    }
}
mod list{
    use crate::{host::HostList,This};
    pub struct Part{pub host:HostList}
    pub struct List{pub earlier:Vec<Part>,pub host:Option<HostList>}
''' + ls + r'''
}
fn main() {
 use host::{HostList,Step::*};
 use list::{List,Part};
 let mut rows=Vec::new();
 for i in 0..32 {
   rows.push(List{earlier:(0..i%5).map(|j| Part{host:HostList{copies:vec![Copy((),(),(j+1)*65536,()),Other]}}).collect(),host:(i%3!=0).then(||HostList{copies:vec![Fill((),(),(31-i)*65536+1,()),Other]})});
 }
 let mut lists:Vec<This>=rows.iter().map(|r|std::ptr::from_ref(r).cast()).collect();
 lists.insert(2,std::ptr::null());
 lists.push(lists[4]);
 for nvidia in [false,true] { for wine in [false,true] {
   NVIDIA.store(nvidia,Relaxed); WINE.store(wine,Relaxed);
   let direct=cfg!(test_native)&&nvidia&&!wine;
   let mut count=0;
   let mut last=(0,0);
   for n in 0..=lists.len() { for t in (0..=512).chain([u64::MAX]){
     let input=std::hint::black_box(&lists[..n]);
     TRACE.store(0,Relaxed);N.store(0,Relaxed);let old=host::sendprep::run(input,t,true);let before=N.load(Relaxed);
     let expected=TRACE.swap(0,Relaxed);N.store(0,Relaxed);let new=host::sendprep::run(input,t,false);let after=N.load(Relaxed);
     assert_eq!(old,new);assert_eq!(expected,TRACE.load(Relaxed));assert_eq!(after,if direct{0}else{before}); count+=1; last=(before,after);
   }}
   assert!(last.0>0);
   println!("windows={} nvidia={} wine={} cases={} old/new allocs per full scan: {:?}",cfg!(test_native),nvidia,wine,count,last);
 }}
}
'''
with tempfile.TemporaryDirectory() as d:
 p=Path(d)/'check.rs';p.write_text(src)
 for args in [[],['--cfg','test_native']]:
  subprocess.run(['rustc','--edition=2024',str(p),*args,'-o',d+'/check'],check=True)
  subprocess.run([d+'/check'],check=True)
